//! Favorites of the active workspace: documents, folders, collections, and tags in the
//! `userdata$<uid>$favorite` table, ordered by fractional index.
//!
//! With a connected session, each command writes to the session first, and the store loads
//! the favorite table of the session into its own directory.

use std::collections::HashSet;

use affine_client::{ClientResult, WorkspaceSession};
use affine_store::{
    StoreResult,
    workspace_db::{
        FavoriteKind, FavoritePosition, FavoriteRef, TableDocId, UserdataTableName, WorkspaceDb,
        YjsTableDoc,
    },
};

use super::{DesktopDocStore, views::DocViews};

const TABLE: TableDocId = TableDocId::Userdata(UserdataTableName::Favorite);

impl DesktopDocStore {
    /// Whether `target` is a favorite of the active workspace.
    pub fn is_favorite(&self, target: &FavoriteRef) -> bool {
        match target.kind {
            FavoriteKind::Doc => self
                .docs
                .get(&target.id)
                .is_some_and(|entry| entry.meta.is_favorite),
            _ => self.directory.db().has_favorite(target).unwrap_or(false),
        }
    }

    /// Add `target` to the top of the favorites or remove it, like `0.27.5`
    /// `FavoriteList.toggle`. Returns whether it is a favorite afterwards.
    pub fn toggle_favorite_target(&mut self, target: &FavoriteRef) -> bool {
        let favorite = self.is_favorite(target);
        let written = if favorite {
            self.write_favorites(
                target,
                |db| db.remove_favorite(target),
                |session, now| session.remove_favorite(target, now),
            )
        } else {
            self.write_favorites(
                target,
                |db| db.place_favorite(target, FavoritePosition::First),
                |session, now| session.place_favorite(target, FavoritePosition::First, now),
            )
        };
        favorite != written
    }

    /// Toggle the favorite of a document. Returns whether it is a favorite afterwards.
    pub fn toggle_favorite(&mut self, doc_id: &str) -> bool {
        if !self.docs.contains_key(doc_id) {
            return false;
        }
        self.toggle_favorite_target(&FavoriteRef::new(FavoriteKind::Doc, doc_id))
    }

    /// Add `source` to the favorites next to the favorite at `position`, or move it there
    /// when it is a favorite already. The order of the Organize tree stays as it is.
    pub fn place_favorite(&mut self, source: &FavoriteRef, position: FavoritePosition<'_>) -> bool {
        self.can_place_favorite(source, position)
            && self.write_favorites(
                source,
                |db| db.place_favorite(source, position),
                |session, now| session.place_favorite(source, position, now),
            )
    }

    /// Whether [`Self::place_favorite`] can drop `source` at `position`.
    pub(crate) fn can_place_favorite(
        &self,
        source: &FavoriteRef,
        position: FavoritePosition<'_>,
    ) -> bool {
        let (FavoritePosition::Before(anchor) | FavoritePosition::After(anchor)) = position else {
            return false;
        };
        !self.is_readonly_sqlite() && anchor != source && self.is_favorite(anchor)
    }

    /// Write to the active session or local directory. The return value reports the local edit.
    fn write_favorites(
        &mut self,
        target: &FavoriteRef,
        local: impl FnOnce(&mut WorkspaceDb) -> StoreResult<Option<Vec<u8>>>,
        connected: impl FnOnce(&mut WorkspaceSession, i64) -> ClientResult<bool>,
    ) -> bool {
        if self.is_readonly_sqlite() {
            return false;
        }
        let now = self.writer_now();
        let mirrored_revision = self.derived.favorite_session_revision;
        match self.with_session(now, |session| {
            let before = with_session_favorite_table(session, YjsTableDoc::revision);
            let changed = connected(session, now).unwrap_or(false);
            let table = with_session_favorite_table(session, |table| {
                let revision = table.revision();
                if Some(revision) == mirrored_revision {
                    return None;
                }
                table.encode_update_v1().ok().map(|bytes| (revision, bytes))
            })
            .flatten();
            Ok((changed, before != mirrored_revision, table))
        }) {
            Some(Ok((changed, reconcile, table))) => {
                if let Some((revision, bytes)) = table {
                    let before = (mirrored_revision.is_some() && reconcile)
                        .then(|| favorite_doc_ids(self.directory.db()));
                    if self
                        .directory
                        .db_mut()
                        .load_table_doc(TABLE, &bytes)
                        .is_ok()
                    {
                        self.derived.favorite_session_revision = Some(revision);
                        if mirrored_revision.is_none() {
                            self.project_favorites();
                        } else {
                            let membership_changed = match before {
                                Some(before) => self.reconcile_favorite_docs(&before),
                                None => self.project_favorite_target(target),
                            };
                            self.favorites_changed(membership_changed);
                        }
                    }
                }
                changed
            }
            Some(Err(_)) => false,
            None => {
                let db = self.directory.db_mut();
                let had_table = db.has_favorite_table();
                let written = matches!(local(db), Ok(Some(_)));
                let _ = db.drain_pending_updates();
                if written {
                    if had_table {
                        let membership_changed = self.project_favorite_target(target);
                        self.favorites_changed(membership_changed);
                    } else {
                        self.project_favorites();
                    }
                }
                written
            }
        }
    }

    /// Load the favorite table of the connected session into the store directory.
    pub(super) fn load_connected_favorites(&mut self) {
        self.derived.favorite_session_revision = None;
        let now = self.writer_now();
        if let Some(Ok(Some((revision, bytes)))) = self.with_session(now, |session| {
            Ok(with_session_favorite_table(session, |table| {
                table
                    .encode_update_v1()
                    .ok()
                    .map(|bytes| (table.revision(), bytes))
            })
            .flatten())
        }) && self
            .directory
            .db_mut()
            .load_table_doc(TABLE, &bytes)
            .is_ok()
        {
            self.derived.favorite_session_revision = Some(revision);
            self.project_favorites();
        }
    }

    fn project_favorite_target(&mut self, target: &FavoriteRef) -> bool {
        if target.kind != FavoriteKind::Doc {
            return false;
        }
        let favorite = self.directory.db().has_favorite(target).unwrap_or(false);
        self.set_favorite_flag(&target.id, favorite)
    }

    fn reconcile_favorite_docs(&mut self, before: &HashSet<String>) -> bool {
        let after = favorite_doc_ids(self.directory.db());
        let mut changed = false;
        for id in before.symmetric_difference(&after) {
            changed |= self.set_favorite_flag(id, after.contains(id));
        }
        changed
    }

    fn set_favorite_flag(&mut self, doc_id: &str, favorite: bool) -> bool {
        if let Some(entry) = self.docs.get_mut(doc_id)
            && entry.meta.is_favorite != favorite
        {
            entry.meta.is_favorite = favorite;
            return true;
        }
        false
    }

    /// Set document favorite flags when a session is bound or the first write creates the table.
    pub(crate) fn project_favorites(&mut self) {
        let favorites = favorite_doc_ids(self.directory.db());
        for entry in self.docs.values_mut() {
            entry.meta.is_favorite = favorites.contains(&entry.meta.id);
        }
        self.touch_meta();
    }
}

fn favorite_doc_ids(db: &WorkspaceDb) -> HashSet<String> {
    db.favorites()
        .into_iter()
        .filter(|record| record.target.kind == FavoriteKind::Doc)
        .map(|record| record.target.id)
        .collect()
}

fn with_session_favorite_table<T>(
    session: &WorkspaceSession,
    read: impl FnOnce(&YjsTableDoc) -> T,
) -> Option<T> {
    let dir = session.directory().lock_directory();
    dir.db().table_doc(TABLE).map(read)
}

impl DocViews {
    /// The favorites that the sidebar shows, in order: documents outside the trash, and
    /// folders, collections, and tags that exist.
    pub(super) fn visible_favorites(
        store: &DesktopDocStore,
        folders: &super::SidebarFolderTree,
        tags: &[super::views::VisibleTag],
    ) -> Vec<FavoriteRef> {
        let favorites = store.directory.db().favorites();
        if favorites.is_empty() {
            return Vec::new();
        }
        let collections: HashSet<_> = store.collections.iter().map(|c| c.id.as_str()).collect();
        let tags: HashSet<_> = tags.iter().map(|tag| tag.definition.id.as_str()).collect();
        favorites
            .into_iter()
            .map(|record| record.target)
            .filter(|target| match target.kind {
                FavoriteKind::Doc => store
                    .docs
                    .get(&target.id)
                    .is_some_and(|entry| !entry.meta.trashed),
                FavoriteKind::Folder => folders.name(&target.id).is_some(),
                FavoriteKind::Collection => collections.contains(target.id.as_str()),
                FavoriteKind::Tag => tags.contains(target.id.as_str()),
            })
            .collect()
    }
}

#[cfg(test)]
mod tests {
    use std::sync::{Arc, Mutex};

    use affine_client::HostKind;
    use affine_store::workspace_db::{FavoriteRow, PageIdSource, WorkspaceDbTableName};
    use blocksuite_playground_doc::fractional_index::generate_n_keys_between;

    use super::*;
    use crate::{
        doc_store::{SessionWriter, load::load_workspace},
        sidebar::{SidebarSection, SidebarState},
        sidebar_tree::SidebarRowIndex,
    };

    #[test]
    fn desktop_favorite_drop_checks_live_anchors_and_allows_new_sources() {
        use FavoritePosition::{After, Before, First, Last};

        let mut store = DesktopDocStore::seed_showcase("2026-12-02");
        let doc = FavoriteRef::new(FavoriteKind::Doc, "doc-arch");
        let folder = FavoriteRef::new(FavoriteKind::Folder, "f-eng");
        let missing = FavoriteRef::new(FavoriteKind::Doc, "missing");
        let source = FavoriteRef::new(FavoriteKind::Doc, "doc-journal-today");
        assert!(store.toggle_favorite_target(&folder));
        for (target, position, expected) in [
            (&source, First, false),
            (&source, Last, false),
            (&source, Before(&doc), true),
            (&source, After(&folder), true),
            (&source, Before(&missing), false),
            (&doc, Before(&doc), false),
            (&folder, After(&folder), false),
            (&missing, After(&folder), true),
        ] {
            assert_eq!(store.can_place_favorite(target, position), expected);
        }
        assert!(!store.toggle_favorite_target(&folder));
        assert!(!store.can_place_favorite(&source, After(&folder)));
        assert!(!store.toggle_favorite_target(&doc));
        assert!(!store.can_place_favorite(&source, Before(&doc)));
    }

    #[test]
    fn large_favorite_reorder_refreshes_sidebar_and_preserves_flags_and_shared_ids() {
        const COUNT: usize = 1_024;
        let mut db = WorkspaceDb::new("workspace", "user", 7);
        db.initialize_meta().unwrap();
        for (n, index) in generate_n_keys_between(None, None, COUNT - 1)
            .unwrap()
            .into_iter()
            .chain([String::new()])
            .enumerate()
        {
            let id = format!("doc:{n:04}");
            db.create_page(PageIdSource::Explicit(&id), &id, 1_000)
                .unwrap();
            if !index.is_empty() {
                db.upsert_userdata_row(
                    UserdataTableName::Favorite,
                    &FavoriteRow {
                        key: format!("doc:{id}"),
                        index,
                    },
                )
                .unwrap();
            }
        }
        let loaded = load_workspace(db, 8).unwrap();
        let mut store = DesktopDocStore::showcase_shell(loaded.directory);
        store.docs = loaded.docs;
        let mut sidebar = SidebarState::default();
        sidebar.expanded_sections = [SidebarSection::Favorites].into();
        let mut rows = SidebarRowIndex::default();
        let original = store.views();
        rows.sync(&sidebar, &store, &original);
        let builds = rows.builds();
        let first = &original.favorites[0];
        let second = &original.favorites[1];
        let last = original.favorites.last().unwrap();
        let place = FavoritePosition::Before(first);

        assert!(!store.place_favorite(first, FavoritePosition::Before(second)));
        assert!(Arc::ptr_eq(&original, &store.views()));
        rows.sync(&sidebar, &store, &store.views());
        assert_eq!(rows.builds(), builds);

        assert!(store.place_favorite(last, place));
        let updated = store.views();
        rows.sync(&sidebar, &store, &updated);
        assert_eq!(rows.builds(), builds + 1);
        assert!(Arc::ptr_eq(&original.visible, &updated.visible));
        assert_eq!(updated.favorites.first(), Some(last));
        assert_eq!(&updated.favorites[1..], &original.favorites[..COUNT - 2]);
        let ordered = store.favorite_docs();
        assert!(
            ordered
                .iter()
                .map(|meta| &meta.id)
                .eq(updated.favorites.iter().map(|item| &item.id))
        );
        assert!(ordered.iter().all(|meta| meta.is_favorite));
        assert!(!store.get_doc("doc:1023").unwrap().meta.is_favorite);
        assert_eq!(store.derived_work().view_builds, 1);
    }

    #[test]
    fn legacy_remote_row_then_first_local_star() {
        let workspace = DesktopDocStore::seed_showcase("2026-12-02")
            .active_workspace()
            .id
            .clone();
        let properties = WorkspaceDbTableName::DocProperties;
        let mut peer = WorkspaceDb::new(&workspace, "user", 19);
        let update = peer
            .upsert_db_row(
                properties,
                &serde_json::json!({"id": "doc:a", "favorite": true}),
            )
            .unwrap();

        for connected in [true, false] {
            let mut db = WorkspaceDb::new(&workspace, "user", 7);
            db.initialize_meta().unwrap();
            for id in ["doc:a", "doc:b"] {
                db.create_page(PageIdSource::Explicit(id), id, 1_000)
                    .unwrap();
            }
            let loaded = load_workspace(db, 8).unwrap();
            let mut store = DesktopDocStore::showcase_shell(loaded.directory);
            store.docs = loaded.docs;
            let session = connected.then(|| {
                let session = Arc::new(Mutex::new(
                    WorkspaceSession::new(&workspace, "user", 17, HostKind::Native, "", "", 1_000)
                        .unwrap(),
                ));
                store.bind_writer(SessionWriter::new(
                    workspace.clone(),
                    Arc::clone(&session),
                    Default::default(),
                    1_001,
                ));
                session
            });
            if let Some(session) = &session {
                let session = session.lock().unwrap();
                let mut directory = session.directory().lock_directory();
                directory
                    .db_mut()
                    .load_db_table(properties, &update)
                    .unwrap();
                assert!(!directory.db().has_favorite_table());
            } else {
                store
                    .directory
                    .db_mut()
                    .load_db_table(properties, &update)
                    .unwrap();
                assert!(!store.directory.db().has_favorite_table());
            }

            assert!(store.toggle_favorite("doc:b"));
            let ids = |store: &DesktopDocStore| {
                store
                    .favorite_docs()
                    .into_iter()
                    .map(|doc| doc.id.clone())
                    .collect::<Vec<_>>()
            };
            assert_eq!(ids(&store), ["doc:b", "doc:a"]);
            for id in ["doc:a", "doc:b"] {
                assert!(
                    store.get_doc(id).unwrap().meta.is_favorite,
                    "{id}, connected={connected}"
                );
            }
            assert!(!store.toggle_favorite("doc:a"));
            assert_eq!(ids(&store), ["doc:b"]);
            let favorites = match session {
                Some(session) => session.lock().unwrap().favorites(),
                None => store.directory.db().favorites(),
            };
            assert!(
                favorites
                    .into_iter()
                    .map(|record| record.target.id)
                    .eq(["doc:b"])
            );
        }
    }

    #[test]
    fn connected_drop_projects_remote_membership_even_when_local_placement_is_unchanged() {
        let mut store = DesktopDocStore::seed_showcase("2026-12-02");
        let a = FavoriteRef::new(FavoriteKind::Doc, "doc-arch");
        let b = FavoriteRef::new(FavoriteKind::Doc, "doc-sync");
        let c = FavoriteRef::new(FavoriteKind::Doc, "doc-board");
        let workspace = store.active_workspace().id.clone();
        let session = Arc::new(Mutex::new(
            WorkspaceSession::new(&workspace, "user", 17, HostKind::Native, "", "", 1_000).unwrap(),
        ));
        {
            let bytes = store
                .directory
                .db()
                .table_doc(TABLE)
                .unwrap()
                .encode_update_v1()
                .unwrap();
            let session = session.lock().unwrap();
            session
                .directory()
                .lock_directory()
                .db_mut()
                .load_table_doc(TABLE, &bytes)
                .unwrap();
        }
        store.bind_writer(SessionWriter::new(
            workspace,
            Arc::clone(&session),
            Default::default(),
            1_010,
        ));
        assert!(store.get_doc(&c.id).is_some());
        let old = store.views();
        {
            let session = session.lock().unwrap();
            let mut dir = session.directory().lock_directory();
            let base = dir
                .db()
                .table_doc(TABLE)
                .unwrap()
                .encode_update_v1()
                .unwrap();
            let mut peer = WorkspaceDb::new(dir.db().space_id(), "user", 19);
            peer.load_userdata_table(UserdataTableName::Favorite, &base)
                .unwrap();
            let update = peer
                .place_favorite(&c, FavoritePosition::First)
                .unwrap()
                .unwrap();
            dir.db_mut().merge_remote_favorites(&update).unwrap();
        }
        assert!(!store.place_favorite(&a, FavoritePosition::Before(&b)));
        assert!(store.is_favorite(&c));
        let refreshed = store.views();
        assert_eq!(refreshed.favorites.len(), old.favorites.len() + 1);
        assert!(!store.place_favorite(&a, FavoritePosition::Before(&b)));
        assert!(Arc::ptr_eq(&refreshed, &store.views()));
    }
}
