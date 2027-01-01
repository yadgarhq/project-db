//! `SyncProjects`, `RegisterProject`, `RenameProject`, `ArchiveProject`,
//! `UnarchiveProject` and `TouchProjects`.
//!
//! One RPC is one transaction (D5), and the D9 claim is taken inside it, so a
//! write and the record that it happened commit together or not at all.
//!
//! # Owned rows (ADR-1781, ADR-1784, ADR-1785)
//!
//! A name is unique among org rows and per owner among owned rows, and every
//! store keeps the project's id. So a rename is a label change (the old name
//! stays as an alias of the same owner), and an archive is a status flip. Both
//! serve owned rows only, with the owner taken from `scope.user_id`; an org row
//! answers `FAILED_PRECONDITION`, because the seeder is its only writer.
//!
//! # Two writers, disjoint by class
//!
//! Organisation-level projects are defined by GitOps rather than created on
//! demand (D43, D52): `SyncProjects` (`write/sync.rs`) is their ONE writer,
//! callable by `project` only and relayed from the D35 seeder (ADR-0934,
//! ADR-0936). `RegisterProject` writes owned rows only (kind PRIVATE or LOCAL)
//! and REFUSES kind ORG with `FAILED_PRECONDITION`, so the two writers are
//! disjoint by `ck_project_class`, the engine's own constraint. Every owned-row
//! verb admits `project`'s leaf only, as `SyncProjects` does (ADR-1007).
//!
//! # The namespace rules that span rows and tables
//!
//! An alias and a live name share one namespace per owner, and an org name and
//! an owned name never coincide (R2). No single constraint can say either: two
//! tables cannot hold one unique index between them, and R2 compares a prefix
//! of one row with another row. So the rules live here (`owned.rs`), under the
//! sync sentinel held shared, and `SyncProjects` applies the other half.

mod archive;
mod grants;
mod owned;
mod register;
mod register_repeat;
mod rename;
mod sync;
mod touch;

pub(crate) use owned::{ambiguous, not_in_scope};
pub(crate) use sync::recorded_scope;
