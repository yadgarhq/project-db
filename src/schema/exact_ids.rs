//! Migration 10, in its own file because `schema.rs` sits at the complexity
//! ceiling (500 lines). It is appended to the same list, and the
//! append-never-edit rule of `schema.rs` binds it the same way.

use yadgar_store::migrate::Migration;

/// **IDS AND CLAIM KEYS COMPARE BYTE FOR BYTE** (ADR-1808, yaadgaar #1490; the
/// same class as task-db's migration 12, #1489).
///
/// Before it, the id and key columns took the server default collation,
/// `utf8mb4_uca1400_ai_ci`, and both `owner_key` columns took `utf8mb4_bin`.
/// Both are PAD SPACE, and the default also folds case and accents, so `'k'`
/// and `'k '` were one claim key and an id in another case, or with a trailing
/// space, matched the stored row. `utf8mb4_nopad_bin` compares the bytes.
///
/// **WHAT MOVES:** every column compared as an id or a key. `project`: `id`,
/// `owner_user_id`, `owner_key`, `created_by`, `updated_by`. `project_alias`:
/// `owner_key`, `project_id`. `project_write` (the claim): `project_id`,
/// `user_id`, `idem_key`. `project_grant`: `project_id`, `team_id`. Each keeps
/// its type, nullability and default; `project.owner_key` stays STORED and
/// generated from the owner. Columns that are joined move together:
/// `p.id = a.project_id`, `p.id = g.project_id` and `p.owner_key =
/// a.owner_key` would otherwise be error 1267, an illegal mix of collations.
///
/// **WHAT STAYS:** `path` and `alias_path` are names, and stay
/// `utf8mb4_general_ci` on purpose (migration 4; `path::refuse_reserved_root`
/// and `write::touch` rely on the fold). `display_name` and `source_repo` are
/// text no query compares as a key. `project_write.rpc` is compared in Rust.
///
/// **NO DUPLICATE CAN APPEAR.** Every value the old collations held apart, the
/// new one holds apart too. Values they called equal were already one row in
/// every PRIMARY KEY and UNIQUE, so each stays unique.
///
/// **THE CHECKS ON MOVED COLUMNS DO NOT READ THEIR BYTES.** MariaDB copies each
/// table and re-validates every CHECK. `ck_project_class` and the owner half of
/// `ck_project_local_owned` test `owner_user_id IS [NOT] NULL` only; the `LIKE`
/// in `ck_project_local_owned` reads `path`, which does not move.
///
/// **THE GRANT FOREIGN KEY IS DROPPED AND RE-ADDED, AND THAT IS THE RELEASE
/// GATE.** MariaDB refuses to change the collation of a column a foreign key
/// uses (error 1833), so `fk_project_grant_project` goes first and comes back
/// last. The re-add validates every grant byte for byte. A grant whose
/// `project_id` matches its project only by case or by a trailing space
/// satisfied the key under the old collation and is an orphan now: the re-add
/// fails with error 1452 and boot refuses. No writer stores one: `SyncProjects`
/// writes the id it read from the row. `MIGRATION_NOTES.md` carries the query
/// that must answer 0 first.
///
/// **SAFE TO RE-RUN, SO NO GUARD.** DDL is not transactional, so a boot can
/// stop between statements before the ledger records 10. `IF [NOT] EXISTS`
/// guards the key, and a MODIFY to the definition a column already has
/// succeeds again, so the next boot re-applies this cleanly. A failed run
/// leaves the key dropped until a run succeeds; boot refuses meanwhile, so no
/// grant is written without it.
///
/// **THE ARGOCD GATE HOLDS THIS RELEASE.** E4 (ADR-1099) admits no `ALTER
/// TABLE ... MODIFY` and no multi-statement migration, so the pin that carries
/// this needs a hand pin with a NEEDS-HUMAN ack.
pub(super) fn migration() -> Migration {
    Migration {
        version: 10,
        name: "exact_ids_and_claim_keys".into(),
        sql: "ALTER TABLE project_grant DROP FOREIGN KEY IF EXISTS fk_project_grant_project;
              ALTER TABLE project
                  MODIFY id            VARCHAR(96)  CHARACTER SET utf8mb4
                                       COLLATE utf8mb4_nopad_bin NOT NULL,
                  MODIFY owner_user_id VARCHAR(64)  CHARACTER SET utf8mb4
                                       COLLATE utf8mb4_nopad_bin NULL,
                  MODIFY owner_key     VARCHAR(64)  CHARACTER SET utf8mb4
                                       COLLATE utf8mb4_nopad_bin
                                       AS (IFNULL(owner_user_id, '')) STORED,
                  MODIFY created_by    VARCHAR(64)  CHARACTER SET utf8mb4
                                       COLLATE utf8mb4_nopad_bin NOT NULL,
                  MODIFY updated_by    VARCHAR(64)  CHARACTER SET utf8mb4
                                       COLLATE utf8mb4_nopad_bin NOT NULL;
              ALTER TABLE project_alias
                  MODIFY owner_key     VARCHAR(64)  CHARACTER SET utf8mb4
                                       COLLATE utf8mb4_nopad_bin NOT NULL,
                  MODIFY project_id    VARCHAR(96)  CHARACTER SET utf8mb4
                                       COLLATE utf8mb4_nopad_bin NOT NULL;
              ALTER TABLE project_write
                  MODIFY project_id    VARCHAR(255) CHARACTER SET utf8mb4
                                       COLLATE utf8mb4_nopad_bin NOT NULL,
                  MODIFY user_id       VARCHAR(64)  CHARACTER SET utf8mb4
                                       COLLATE utf8mb4_nopad_bin NOT NULL,
                  MODIFY idem_key      VARCHAR(255) CHARACTER SET utf8mb4
                                       COLLATE utf8mb4_nopad_bin NOT NULL;
              ALTER TABLE project_grant
                  MODIFY project_id    VARCHAR(96)  CHARACTER SET utf8mb4
                                       COLLATE utf8mb4_nopad_bin NOT NULL,
                  MODIFY team_id       VARCHAR(96)  CHARACTER SET utf8mb4
                                       COLLATE utf8mb4_nopad_bin NOT NULL;
              ALTER TABLE project_grant
                  ADD CONSTRAINT fk_project_grant_project
                  FOREIGN KEY IF NOT EXISTS (project_id)
                  REFERENCES project (id) ON DELETE CASCADE"
            .into(),
    }
}
