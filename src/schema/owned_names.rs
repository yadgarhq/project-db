//! Migration 8, in its own file only because `schema.rs` sits at the
//! complexity ceiling (500 lines). It is appended to the same list, and the
//! append-never-edit rule of `schema.rs` binds it the same way.

use yadgar_store::migrate::Migration;

/// **OWNED NAMES** (ADR-1781; `plans/projects-refactor-2026-12-22.md`, PX2).
/// Two users may each own a project with one name, so the name stops being
/// unique on its own. It is unique among org rows and per owner among owned
/// rows, and every store keeps the project's id rather than its name.
///
/// **`owner_key` IS A STORED GENERATED COLUMN, because MariaDB treats every
/// `NULL` in a unique index as distinct.** `UNIQUE (owner_user_id, path)` would
/// let two org rows (owner `NULL`) share a name. `IFNULL(owner_user_id, '')`
/// puts every org row in one partition, `''`, and each owner in its own. It is
/// derived from the owner column, so it cannot disagree with it (ADR-0569).
/// `path` keeps its `utf8mb4_general_ci` pin, so a name stays case-insensitive
/// within its partition.
///
/// **`ck_project_class_path` GOES, `ck_project_local_owned` COMES.** The old
/// CHECK read the class off the `local/` prefix: owner present exactly when the
/// name is `local/...`. A PRIVATE row is now an owned repo name such as
/// `torvalds/linux`, with no prefix. What still holds is one direction: a
/// `local/` name is always owned. `ck_project_class` (exactly one of
/// `source_repo` and `owner_user_id`) stays.
///
/// **`project_alias.owner_key` IS A PLAIN COLUMN, COPIED FROM THE ROW AT WRITE
/// TIME**, and its primary key becomes `(owner_key, alias_path)`: an alias is a
/// former name of ONE owner's row and resolves only for that owner (or for
/// everyone, `''`, on an org row). A generated column cannot read another
/// table, and the cut-over SQL (runbook step 10) inserts it by name.
///
/// **BOTH `owner_key` COLUMNS COLLATE `utf8mb4_bin` (ADR-1758):** an owner is a
/// user id compared byte for byte, never folded. **The alias column keeps a
/// `''` DEFAULT only for the backfill**, then drops it: an alias insert that
/// names no owner is refused rather than silently put in the org partition,
/// where it would resolve for everyone (fail closed).
///
/// **`project_write` IS RE-KEYED FROM NAME TO ID.** Its `project_id` is the
/// Scope's project, which was the name and is now the id. The join states
/// `COLLATE utf8mb4_general_ci` on the `project_write` side, because that
/// column takes the server default and `path` does not (error 1267 otherwise).
/// `UPDATE IGNORE`: two ASCII-case spellings of one name would map onto one
/// primary key, and the loser is a finished replay. A row whose `project_id` is
/// neither empty (a scope with no project) nor an id afterwards names no
/// project and is deleted, as a finished replay.
///
/// **EVERY CLAUSE IS RE-RUNNABLE.** DDL is not transactional on this engine,
/// so a failure between statements leaves the ledger row unwritten and the next
/// boot runs all of it again. `IF [NOT] EXISTS` guards each DDL clause; the
/// primary key swap drops and re-adds the same key; the re-key finds no name
/// left to rewrite; and the delete spares every `yadgar:project:` id, so a
/// re-run keeps the rows the first run rewrote.
pub(super) fn migration() -> Migration {
    Migration {
        version: 8,
        name: "project_owned_names".into(),
        sql: "ALTER TABLE project
                ADD COLUMN IF NOT EXISTS owner_key
                  VARCHAR(64) CHARACTER SET utf8mb4 COLLATE utf8mb4_bin
                  AS (IFNULL(owner_user_id, '')) STORED AFTER owner_user_id;
              ALTER TABLE project
                ADD UNIQUE KEY IF NOT EXISTS uq_project_owner_path (owner_key, path);
              ALTER TABLE project DROP INDEX IF EXISTS uq_project_path;
              ALTER TABLE project DROP CONSTRAINT IF EXISTS ck_project_class_path;
              ALTER TABLE project
                ADD CONSTRAINT IF NOT EXISTS ck_project_local_owned
                  CHECK (path NOT LIKE 'local/%' OR owner_user_id IS NOT NULL);
              ALTER TABLE project_alias
                ADD COLUMN IF NOT EXISTS owner_key
                  VARCHAR(64) CHARACTER SET utf8mb4 COLLATE utf8mb4_bin
                  NOT NULL DEFAULT '' FIRST;
              UPDATE project_alias a JOIN project p ON p.id = a.project_id
                 SET a.owner_key = p.owner_key;
              ALTER TABLE project_alias ALTER COLUMN owner_key DROP DEFAULT;
              ALTER TABLE project_alias
                DROP PRIMARY KEY, ADD PRIMARY KEY (owner_key, alias_path);
              UPDATE IGNORE project_write w JOIN project p
                  ON w.project_id COLLATE utf8mb4_general_ci = p.path
                 SET w.project_id = p.id;
              DELETE FROM project_write
               WHERE project_id <> '' AND project_id NOT LIKE 'yadgar:project:%'"
            .into(),
    }
}
