//! What a project path is, and the chain of ancestors a resolution walks.
//!
//! **THIS IS THE MODULE'S SUBJECT, not a validation helper beside it.** D53 says
//! a project id is a slash-separated path whose depth carries meaning, and D52
//! says this module is what decides which such values are real. Everything else
//! here is storage; the grammar is the decision.
//!
//! **ADR-0227: AN IDENTITY IS NEVER DERIVED.** Nothing in this file guesses,
//! trims, lowercases, or repairs a path. A caller supplies one that satisfies
//! the grammar or the call is refused with the reason. Normalising would be the
//! same failure one layer down from the one the registry exists to remove: two
//! spellings quietly becoming one scope is as bad as one spelling quietly
//! becoming two.
//!
//! **THE GRAMMAR IS DELIBERATELY NARROWER THAN "A STRING WITH SLASHES IN IT",
//! and the reason is measured rather than aesthetic.** `plans/client-agent-agnostic.md`
//! records what a required free-text parameter actually receives: yadgar's own
//! corpus carries eighteen distinct `directory_context` values that are PROSE
//! rather than paths — `"debugging opsecrets nixos-quinyx"` and its like —
//! because a parameter's name invites a description. Every one of those contains
//! a space. Refusing anything outside `[A-Za-z0-9._-]` per segment is the
//! cheapest guard that catches the whole observed class, and it costs nothing a
//! real repository or service directory name needs.
//!
//! # What is NOT enforced here, and why not
//!
//! **THERE IS NO DEPTH CAP.** D53 says depth is capped and that the limit is
//! CONFIGURATION (D43), and ADR-0569 says a configuration knob has no
//! compiled-in default — a value nobody chose, used as if somebody had, is
//! exactly what that rule exists to delete. So the cap needs a line in
//! `yadgarhq/config`'s `project-db.yaml`, that file holds zero knobs and, per
//! ADR-0740, is no longer mounted in this repository at all — inventing a
//! constant here to stand in for it would be the defect rather than a
//! placeholder for the fix. What bounds
//! a path today is its LENGTH: [`MAX_LEN`] is the width of the column that
//! stores it, so a path longer than the store can hold is refused with a
//! sentence instead of being truncated by the engine. That is a length bound and
//! it is not a depth cap; the cap is filed rather than improvised.
//!
//! **AND THE PATHS THIS STORE MUST ACCEPT ARE DEEP.** The private class of
//! project ids is keyed on the FULL directory path rather than on its basename,
//! because `local/<basename>` collides between two unrelated directories that
//! happen to share a name — and a collision here is two projects sharing one
//! partition key, which is the failure this whole module exists to prevent. So a
//! real id carries a segment per directory, the client TRIMS FOR LENGTH rather
//! than for depth, and a depth cap invented here would refuse an id the client
//! legitimately produced.

use tonic::Status;

use crate::pb::yadgar::project::v1::ProjectKind;

/// The width of `project.path` and of `project_alias.alias_path`.
///
/// **THE CHECK EXISTS SO THE REFUSAL IS A SENTENCE.** Without it the engine
/// decides: MariaDB in strict mode answers "Data too long for column 'path'",
/// which names a column a caller has never heard of, and in a non-strict mode it
/// TRUNCATES — which mints a second project silently, the precise failure D52
/// describes. One number, checked here, and it is the same number the migration
/// declares.
pub const MAX_LEN: usize = 255;

/// The one segment RESERVED from the organisation namespace.
///
/// **THE PRIVATE CLASS OF PROJECT IDS LIVES UNDER THIS SEGMENT, WHICH IS
/// PRECISELY WHY NOBODY MAY OWN IT.** A directory that is not a repository is
/// registered beneath it and is visible only to the account that owns it; an
/// organisation project is `<org>/<repo>` and is visible to everyone. The two
/// classes share one namespace and are told apart by the FIRST SEGMENT alone.
///
/// **A REGISTRATION AT THE BARE SEGMENT WOULD SWALLOW THE WHOLE CLASS.** An
/// unregistered path resolves to its nearest registered ANCESTOR rather than
/// failing (D52 as amended by D53) — so with a row at `local`, every private
/// path in the estate resolves to it with `exact: false`, and every scoped write
/// is then stamped with one partition key belonging to whoever registered it
/// first. That is the split-corpus failure of D52 arriving through the root of a
/// namespace instead of through a typo.
///
/// **AND THE DOOR ONLY OPENS ONE WAY.** `local` could only be claimed as an
/// org row, and an org row is renamed by nobody: the seeder is its only writer
/// (ADR-0936). A `local` claimed by anybody could never be renamed away.
pub const RESERVED_ROOT: &str = "local";

/// Refuse the bare [`RESERVED_ROOT`], and only the bare segment.
///
/// **`local/<anything>` STAYS REGISTRABLE, and that is the whole precision of
/// this check.** The reservation is about the ORGANISATION SEGMENT, not about
/// the prefix: `local/notes` IS the LOCAL class, and refusing it
/// would delete the class the segment is reserved to carry. The comparison is
/// equality rather than `starts_with` for the same reason [`ancestors`] splits
/// on `/`: `locals` is a different organisation that merely shares five
/// characters.
///
/// **THE EQUALITY IS ASCII-CASE-INSENSITIVE, AND THE STORE IS WHAT DECIDES
/// THAT.** `project.path` and `project_alias.alias_path` collate
/// `utf8mb4_general_ci` (`crate::schema`, migration 4), which is case- AND
/// accent-insensitive. That is DECLARED rather than inherited: migration 2
/// still names no `COLLATE` for `alias_path`, so without migration 4 that
/// column takes `@@collation_server` and this guard rests on a setting no
/// deployment states. Migration 1's `path` column has since been amended to
/// declare `COLLATE utf8mb4_general_ci` directly (`crate::schema`,
/// `create_project`); migration 4 remains the formal declaration for
/// `alias_path` and reasserts the same value on `path`. The unique index
/// therefore holds ONE slot for every ASCII-case spelling of the segment, so a
/// byte-exact comparison here would let `LOCAL` pass the guard. Folding case is
/// what closes that.
///
/// **ASCII CASE IS THE WHOLE OF WHAT THE COLLATION FOLDS HERE, and that is a
/// property of the GRAMMAR rather than of this line.** The accent-insensitive
/// half has nothing to act on, because [`validate`] runs before this at both
/// call sites and admits only `[A-Za-z0-9._-]` — no accented character ever
/// reaches the comparison. Measured on the same engine, within that alphabet:
/// `lo-cal`, `l.ocal` and `lo_cal` all compare UNEQUAL to `local`, and `LoCaL`
/// compares equal. So no migration is needed to make this safe, and
/// `the_segment_alphabet_is_ascii_only_which_is_what_bounds_the_collation_guard`
/// reddens if anybody widens the alphabet out from under that reasoning.
///
/// **IT IS NOT FOLDED INTO [`validate`], AND THAT IS A DECISION RATHER THAN A
/// PLACEMENT.** [`validate`] asks whether a value is a project path at all, and
/// `local` is a perfectly well-formed one; this asks whether a well-formed path
/// may be OWNED. Folding the two together would apply the refusal to every
/// caller of [`validate`] — including `TouchProjects`, which validates each path
/// in a batch and refuses the whole flush on the first failure, on the stated
/// ground that one bad path must never block the flush for every other project
/// for ever. So the check is opt-in per call site, and the sites that take it
/// are the two that can MINT or FOLLOW an ownership claim: `register` and
/// `resolve`. `GetProject` and `ListProjects` deliberately do not, because an
/// operator holding a store that already contains such a row needs to be able to
/// see it.
///
/// **FAIL LOUD, NEVER COERCE (ADR-0569).** The refusal names the value rather
/// than quietly rewriting it into something registrable: a silently rewritten
/// identity is the same failure one layer down from the one this module exists
/// to remove.
pub fn refuse_reserved_root(what: &'static str, path: &str) -> Result<(), Status> {
    if path.eq_ignore_ascii_case(RESERVED_ROOT) {
        // THE CALLER'S OWN SPELLING, not the constant. Answering `LOCAL` with a
        // message that says `"local"` tells somebody their value was something
        // it was not, which is the quiet rewriting of an identity ADR-0569
        // refuses. Safe to echo: anything reaching this branch is the length of
        // `RESERVED_ROOT`, so the no-echo rule `validate` applies to an
        // over-long value has nothing to protect here.
        return Err(Status::invalid_argument(format!(
            "{what} is {path:?}, which is the RESERVED segment {RESERVED_ROOT:?} and is not an \
             organisation — the store folds ASCII case, so every spelling of it is one key. \
             It is the first segment of the private class of project ids — a directory that is \
             not a repository is registered beneath it — so a project owning it would be the \
             nearest registered ancestor of every private path in the estate, and every one of \
             them would resolve into it (D52, D53). Name the project itself, such as \
             \"{RESERVED_ROOT}/notes\" (ADR-1784)"
        )));
    }
    Ok(())
}

/// Whether *path* is a `local/` name — the LOCAL kind when owned (ADR-1784).
///
/// **THE PREDICATE THE ENGINE'S OWN CHECK APPLIES, spelled in Rust.**
/// `ck_project_local_owned` (`crate::schema`, migration 8) is
/// `path NOT LIKE 'local/%' OR owner_user_id IS NOT NULL`, evaluated under
/// `utf8mb4_general_ci`, which folds ASCII case. This must agree with it
/// exactly, or a row the Rust side classifies one way is refused by the engine
/// as `Status::internal` naming nothing (`sql::internal`).
///
/// **THE SEGMENT, NEVER THE PREFIX**, for the reason
/// [`refuse_reserved_root`] gives about `locals`: splitting on `/` is what makes
/// `local-mirror` a different organisation rather than a private path. And ASCII
/// case is the whole of what either side folds, because [`validate`] admits only
/// `[A-Za-z0-9._-]`.
///
/// **THE BARE SEGMENT IS NOT IN THE CLASS, and the two rules agree on that too.**
/// `local` does not match `local/%`, and it has no `/` to split on — so this
/// answers `false`, the engine agrees, and the row is org-class. Nothing can
/// register it in any case: [`refuse_reserved_root`] refuses it ahead of every
/// caller that could mint one.
pub fn is_private_class(path: &str) -> bool {
    path.split_once('/')
        .is_some_and(|(root, _)| root.eq_ignore_ascii_case(RESERVED_ROOT))
}

/// The prefix of every user id `iam-db` mints: `yadgar:user:<uuidv7>`.
pub const USER_ID_PREFIX: &str = "yadgar:user:";

/// The uuid of a canonical *user_id*, or `None` when it is not one. An owned
/// row's owner must be canonical (ADR-1781); the name is ADR-0954's.
///
/// **THE RENDERING IS ADR-0954's:** the user id with [`USER_ID_PREFIX`] removed,
/// which is the lowercase hyphenated uuidv7 `iam-db` mints. The prefix is
/// removed because its colons are not a segment character; the uuid stays
/// because it discloses nothing, where a username would put personal data into
/// every project id.
///
/// **CANONICAL OR NOTHING — FAIL CLOSED.** `Uuid::try_parse` also admits the
/// upper-case, braced, `urn:uuid:` and un-hyphenated spellings, so parsing alone
/// is not the test: the value must ALSO equal the uuid's own lowercase
/// hyphenated rendering, byte for byte, and be a version-7 RFC 4122 uuid. A
/// value that fails any of that — empty, unprefixed, upper-case, another URN
/// kind, trailing whitespace — is not a user id this estate mints, so it owns no
/// segment and registers no private path. Folding or trimming it into one
/// instead would let a caller whose id is malformed claim the segment of
/// somebody whose id is not.
pub fn account_segment(user_id: &str) -> Option<&str> {
    let seg = user_id.strip_prefix(USER_ID_PREFIX)?;
    let uuid = uuid::Uuid::try_parse(seg).ok()?;
    let canonical = uuid.get_version_num() == 7
        && uuid.get_variant() == uuid::Variant::RFC4122
        && uuid.hyphenated().to_string() == seg;
    canonical.then_some(seg)
}

/// The kind a stored row is, computed from its owner and its name and never
/// stored (`ProjectKind`, ADR-1781): no owner is ORG; an owner and a name
/// whose first segment folds to `local` is LOCAL; any other owned name is
/// PRIVATE. The fold is the engine's, so this agrees with
/// `ck_project_local_owned` about which names are `local/`.
pub fn kind_of(owned: bool, path: &str) -> ProjectKind {
    match (owned, is_private_class(path)) {
        (false, _) => ProjectKind::Org,
        (true, true) => ProjectKind::Local,
        (true, false) => ProjectKind::Private,
    }
}

/// The kind an owned registration or rename asks for, checked against its
/// name (ADR-1784). LOCAL is exactly `local/<one segment>`; PRIVATE is two or
/// more segments whose first is not `local`. ORG is `FAILED_PRECONDITION`:
/// the name may be fine, and what refuses it is that org rows come from
/// `SyncProjects` alone (ADR-0936). Anything else is `INVALID_ARGUMENT`.
/// `path` has passed [`validate`] already.
pub fn owned_kind(what: &'static str, kind: i32, path: &str) -> Result<ProjectKind, Status> {
    let segments = path.split('/').count();
    match ProjectKind::try_from(kind) {
        Ok(ProjectKind::Local) if is_private_class(path) && segments == 2 => Ok(ProjectKind::Local),
        Ok(ProjectKind::Local) => Err(Status::invalid_argument(format!(
            "{what} is {path:?}, and a LOCAL project is named `local/<folder>`: exactly one \
             segment after `local/` (ADR-1784)"
        ))),
        Ok(ProjectKind::Private) if !is_private_class(path) && segments >= 2 => {
            Ok(ProjectKind::Private)
        }
        Ok(ProjectKind::Private) => Err(Status::invalid_argument(format!(
            "{what} is {path:?}, and a PRIVATE project is named like a repository: two or more \
             segments, such as \"owner/repo\" or \"group/sub/repo\", not under `local/` \
             (ADR-1781, ADR-1784)"
        ))),
        Ok(ProjectKind::Org) => Err(Status::failed_precondition(format!(
            "{what} {path:?} was sent with kind ORG. Organisation projects are declared in the \
             GitOps repository and written by the seeder through SyncProjects (ADR-0934, \
             ADR-0936); this verb serves owned PRIVATE and LOCAL projects only"
        ))),
        Ok(ProjectKind::Unspecified) | Err(_) => Err(Status::invalid_argument(format!(
            "kind is {kind}, which names no owned kind. Send PROJECT_KIND_PRIVATE or \
             PROJECT_KIND_LOCAL (ADR-1784)"
        ))),
    }
}

/// The first segment of a validated path.
pub fn first_segment(path: &str) -> &str {
    path.split('/').next().unwrap_or(path)
}

/// Every character a path segment may contain.
///
/// Stated as a set rather than as "not these": an allowlist that meets an
/// unexpected character refuses it, and a denylist admits it. A path is a
/// partition key, and admitting something nobody considered is how the corpus
/// splits in two.
fn segment_is_legal(segment: &str) -> bool {
    !segment.is_empty()
        && segment != "."
        && segment != ".."
        && segment
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '_' | '-'))
}

/// Refuse anything that is not a project path.
///
/// `what` names the field being checked, so a caller reading the refusal knows
/// which of `from_path` and `to_path` it is about.
pub fn validate(what: &'static str, path: &str) -> Result<(), Status> {
    if path.is_empty() {
        return Err(Status::invalid_argument(format!(
            "{what} is required and is never derived: a project path is supplied by the caller \
             or the call is refused (ADR-0227). It is a slash-separated path such as \
             \"acme/forecast\" (D53)"
        )));
    }
    // BEFORE the value is echoed anywhere below. A refusal that interpolates an
    // unbounded caller string into a message is a caller deciding how large this
    // service's log lines are.
    if path.len() > MAX_LEN {
        return Err(Status::invalid_argument(format!(
            "{what} is {} characters and the limit is {MAX_LEN}. The value is not repeated here \
             because it is longer than any message this service writes",
            path.len()
        )));
    }
    if path.starts_with('/') || path.ends_with('/') {
        return Err(Status::invalid_argument(format!(
            "{what} must not begin or end with a slash: {path:?}. A project path names a \
             hierarchy of segments (D53), and a leading or trailing slash is an empty segment"
        )));
    }
    for segment in path.split('/') {
        if !segment_is_legal(segment) {
            return Err(Status::invalid_argument(format!(
                "{what} contains the segment {segment:?}, which is not a project path segment: \
                 {path:?}. A segment is one or more of A-Z a-z 0-9 . _ - and is neither \".\" \
                 nor \"..\". Spaces and punctuation are refused because a required free-text \
                 identifier attracts a DESCRIPTION, and a description accepted as an identity \
                 mints a project nobody meant to create (D52)"
            )));
        }
    }
    Ok(())
}

/// The path and every ancestor of it, DEEPEST FIRST.
///
/// `a/b/c` yields `["a/b/c", "a/b", "a"]`. The order is the order a resolution
/// prefers them in, so the caller of this function does not re-derive it.
///
/// **SEGMENT-WISE, NEVER BY STRING PREFIX, and that difference is the whole
/// point of the function existing at all.** A registered `acme/team` is NOT an
/// ancestor of `acme/teamx/svc`, and a `starts_with` implementation says it is —
/// silently filing one project's work under a project that merely shares its
/// first seven characters. Splitting on `/` is what makes the hierarchy semantic
/// (D53) rather than a naming convention.
pub fn ancestors(path: &str) -> Vec<&str> {
    let mut out = vec![path];
    let mut rest = path;
    while let Some(cut) = rest.rfind('/') {
        rest = &rest[..cut];
        out.push(rest);
    }
    out
}

#[cfg(test)]
mod tests;
