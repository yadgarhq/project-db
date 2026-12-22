//! The two guards a sync applies over OWNED names (ADR-1781 R2, ADR-1785
//! OQ3), after the sentinel lock and before any write. Each refusal names the
//! declared root or project and a COUNT, never an owner: whose names they are
//! is not the seeder's to learn.
//!
//! Every declared project sits strictly under a declared root (`validate`),
//! so the root guard covers projects too. `local/` names are never under a
//! root (a sync refuses to declare `local`), so they never block one.

use std::collections::HashMap;

use sqlx::{MySql, Transaction};
use tonic::Status;

use super::Declared;
use crate::sql::{holes, internal};

/// A declared root whose segment is the first segment of an owned non-`local/`
/// live name is refused: the root would reserve a namespace a user already
/// holds a project in (R2). An admin resolves those rows first (OQ3).
pub(super) async fn refuse_roots_over_owned_names(
    tx: &mut Transaction<'_, MySql>,
    declared: &[Declared<'_>],
) -> Result<(), Status> {
    // GROUP BY folds case under the column's collation; the keys are folded
    // here to match `Declared::key`.
    let counts: Vec<(String, i64)> = sqlx::query_as(
        "SELECT SUBSTRING_INDEX(path, '/', 1) AS root, COUNT(*) FROM project
          WHERE owner_user_id IS NOT NULL AND path NOT LIKE 'local/%'
          GROUP BY root",
    )
    .fetch_all(&mut **tx)
    .await
    .map_err(internal)?;
    let by_root: HashMap<String, i64> = counts
        .into_iter()
        .map(|(root, n)| (root.to_ascii_lowercase(), n))
        .collect();
    for d in declared.iter().filter(|d| !d.key.contains('/')) {
        if let Some(&n) = by_root.get(&d.key) {
            return Err(Status::failed_precondition(format!(
                "the root {:?} would reserve a namespace that holds {n} private project{}. \
                 Nothing was written. A seeded namespace is reserved whole (ADR-1781), so an \
                 administrator resolves those projects before the root is declared (ADR-1785)",
                d.path,
                if n == 1 { "" } else { "s" }
            )));
        }
    }
    Ok(())
}

/// A declared row whose name equals an owned alias is refused: the alias would
/// make the name resolve to two rows for its owner. The count is of owners'
/// aliases at that name.
pub(super) async fn refuse_owned_aliases(
    tx: &mut Transaction<'_, MySql>,
    declared: &[Declared<'_>],
) -> Result<(), Status> {
    // AUDIT: the only interpolation is `holes`, a run of `?`.
    let sql = format!(
        "SELECT alias_path, COUNT(*) FROM project_alias
          WHERE owner_key <> '' AND alias_path IN ({})
          GROUP BY alias_path",
        holes(declared.len())
    );
    let mut query = sqlx::query_as::<_, (String, i64)>(sqlx::AssertSqlSafe(sql));
    for d in declared {
        query = query.bind(d.path);
    }
    let found = query.fetch_all(&mut **tx).await.map_err(internal)?;
    let Some((alias, n)) = found.into_iter().next() else {
        return Ok(());
    };
    let folded = alias.to_ascii_lowercase();
    let path = declared
        .iter()
        .find(|d| d.key == folded)
        .map_or(alias.as_str(), |d| d.path);
    Err(Status::failed_precondition(format!(
        "{path:?} is the former name of {n} owned project{} ({n} alias{}). Nothing was written. \
         Declaring it would make one name mean two projects for its owner (ADR-1781); an \
         administrator resolves the alias first (ADR-1785)",
        if n == 1 { "" } else { "s" },
        if n == 1 { "" } else { "es" }
    )))
}
