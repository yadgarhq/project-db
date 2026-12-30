//! The `test-support` injection queue (ADR-1616, stage B2): an engine error
//! the next write transaction answers before its first statement, so
//! `tests/deadlock_status.rs` drives the production mapping. In every build
//! without `test-support`, [`ProjectDb::injected`] does nothing.

#[cfg(feature = "test-support")]
use sqlx::MySqlPool;
use tonic::Status;

use super::ProjectDb;

impl ProjectDb {
    /// The same service, whose next write transactions each answer one of
    /// `errors` (1213, 1205 or 1020) before their first statement, in order
    /// (`test-support` only). The error is a real engine error raised with
    /// `SIGNAL` inside the transaction, so the mapping under test is the one
    /// production takes (ADR-1616, `tests/deadlock_status.rs`).
    #[cfg(feature = "test-support")]
    pub fn with_injected(pool: MySqlPool, errors: impl IntoIterator<Item = u16>) -> Self {
        let db = Self::new(pool);
        db.injected.lock().expect("injected").extend(errors);
        db
    }

    /// How many injected errors no transaction has answered yet.
    #[cfg(feature = "test-support")]
    pub fn injected_left(&self) -> usize {
        self.injected.lock().expect("injected").len()
    }

    /// Answer the next injected error inside `tx`, if any. A no-op in every
    /// build without `test-support`.
    pub(crate) async fn injected(
        &self,
        tx: &mut sqlx::Transaction<'_, sqlx::MySql>,
    ) -> Result<(), Status> {
        #[cfg(feature = "test-support")]
        {
            let next = self.injected.lock().expect("injected").pop_front();
            let sql = match next {
                Some(1213) => "SIGNAL SQLSTATE '40001' SET MYSQL_ERRNO = 1213, MESSAGE_TEXT = 'injected deadlock'",
                Some(1020) => "SIGNAL SQLSTATE 'HY000' SET MYSQL_ERRNO = 1020, MESSAGE_TEXT = 'injected record has changed since last read'",
                Some(1205) => "SIGNAL SQLSTATE 'HY000' SET MYSQL_ERRNO = 1205, MESSAGE_TEXT = 'injected lock wait timeout'",
                Some(other) => panic!("no injection for engine error {other}"),
                None => return Ok(()),
            };
            sqlx::raw_sql(sql)
                .execute(&mut **tx)
                .await
                .map_err(crate::sql::internal)?;
        }
        #[cfg(not(feature = "test-support"))]
        let _ = tx;
        Ok(())
    }
}
