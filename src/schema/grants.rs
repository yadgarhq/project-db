//! Migration 7, moved here unchanged from `schema.rs` (stage B2) because
//! `schema.rs` sits at the complexity ceiling (500 lines) and migration 9 had to
//! be appended. The SQL is byte for byte as it shipped:
//! `tests/migrations_frozen.rs` pins its digest. The append-never-edit rule of
//! `schema.rs` binds it the same way.

use yadgar_store::migrate::Migration;

/// **TEAM GRANTS ON ORG ROWS** (ADR-0962, ADR-0963 (1), team access stage 4):
/// one row per (project, team), level read (1) or read-write (2), written only
/// by `SyncProjects`. Deleted, not archived: a grant is not a partition key
/// (ADR-0934), and its history is the GitOps log. `team_id` is no foreign key,
/// because teams live in `iam-db`; a grant naming an unknown team matches
/// nobody. The CHECK keeps `GRANT_LEVEL_UNSPECIFIED` (0) out of the table.
pub(super) fn migration() -> Migration {
    Migration {
        version: 7,
        name: "project_grant".into(),
        sql: "CREATE TABLE IF NOT EXISTS project_grant (
                  project_id VARCHAR(96) NOT NULL,
                  team_id    VARCHAR(96) NOT NULL,
                  level      TINYINT     NOT NULL,
                  PRIMARY KEY (project_id, team_id),
                  CONSTRAINT fk_project_grant_project FOREIGN KEY (project_id)
                      REFERENCES project (id) ON DELETE CASCADE,
                  CONSTRAINT ck_project_grant_level CHECK (level IN (1, 2))
              ) ENGINE=InnoDB DEFAULT CHARSET=utf8mb4"
            .into(),
    }
}
