//! `ResolveProject`, `GetProject` and `ListProjects`.

use sqlx::{MySqlConnection, Row};
use tonic::Status;
use yadgar_dial::Deadline;

use crate::path;
use crate::pb::yadgar::project::v1::*;
use crate::pooled::Pooled;
use crate::rows::{row_to_project, COLUMNS};
use crate::service::ProjectDb;
use crate::sql::{holes, internal, subtree, ESCAPE};

mod grants;

/// D56 bounds reads: an unbounded page is how one caller takes the whole table.
///
/// Every caller must get the same page shape from this service, so both
/// ceilings below are a CONTRACT rather than a per-deployment knob (census
/// 965). Recorded drift, not reconciled here: iam-db caps at 200; task-db
/// and project-db at 500.
const MAX_PAGE: i32 = 500; // ADR-0569-EXCEPTION(CB): contract bound, not a per-deployment knob (census 965)
const DEFAULT_PAGE: i32 = 50; // ADR-0569-EXCEPTION(CB): contract bound, not a per-deployment knob (census 965)

impl ProjectDb {
    /// THE load-bearing rpc. Every scoped write in the estate resolves its
    /// candidate path here before it is stamped on a record.
    ///
    /// **NOTHING IS EVER CREATED, and that is the whole of D52.** Auto-creation
    /// on first write is how a typo becomes a permanent scope: one transposed
    /// character mints a project, writes land in it, and nothing ever surfaces
    /// that the corpus has been split in two. No `INSERT` is reachable from this
    /// function.
    ///
    /// **AN UNREGISTERED PATH RESOLVES TO ITS NEAREST REGISTERED ANCESTOR
    /// RATHER THAN FAILING** (D52 as amended by D53), so a typo lands in a real
    /// parent and a genuinely new service directory works before anyone
    /// registers it. The soft failure is made VISIBLE rather than silent:
    /// `exact` is false, and the caller surfaces that as a D39 notice naming the
    /// id to register. Only when NO ancestor is registered does this refuse.
    ///
    /// **PER CALLER (ADR-1781).** The candidate set is every org row plus the
    /// rows `scope.user_id` owns, live names and aliases alike; another user's
    /// rows are never in it. With no Scope (the boot load) only org rows match.
    ///
    /// **AN ANCESTOR IS FOUND THROUGH AN ALIAS TOO.** A rename is an alias and
    /// never a rewrite (D53), so renaming `<root>/wfm` leaves every descendant
    /// path in every record still naming the old parent. If the walk consulted
    /// live paths only, one rename would strand the entire subtree beneath it —
    /// which is precisely the rewrite the alias exists to avoid, arriving as a
    /// resolution failure instead of as a migration.
    pub(crate) async fn resolve(
        &self,
        req: ResolveProjectRequest,
        deadline: Deadline,
    ) -> Result<ResolveProjectResponse, Status> {
        path::validate("candidate_path", &req.candidate_path)?;
        // BEFORE `ancestors`, NOT AFTER, and the ordering is load-bearing rather
        // than tidy. The reserved segment is dropped from the chain below, so a
        // candidate that IS the bare segment would filter down to an empty chain
        // — and `holes(0)` renders `IN ()`, which is a syntax error the caller
        // would receive as `INTERNAL "storage error"`. Refusing it here answers
        // the same question with the reason in it.
        path::refuse_reserved_root("candidate_path", &req.candidate_path)?;

        // THE RESERVED SEGMENT IS NOT AN ANCESTOR OF ANYTHING, EVEN IF A ROW
        // SITS ON IT. `register` refuses to mint one now, and a code-only guard
        // does not remove a row an earlier build already accepted — so the walk
        // is what has to be closed, not only the write. Dropping the segment
        // from the chain covers BOTH arms of the union below, because the same
        // list is bound twice: an alias at `local` is neutralised by the same
        // line as a live path at `local`, with no second guard to keep in step.
        //
        // ASCII CASE IS FOLDED HERE FOR THE SAME REASON THE REFUSAL ABOVE FOLDS
        // IT, and this comparison must stay THE SAME comparison as that one. The
        // walk is evaluated by the ENGINE, and `p.path IN (…)` compares under the
        // column's collation — `utf8mb4_general_ci`, which `crate::schema`
        // declares in migration 4 — so a chain still carrying `LOCAL` matches a row
        // spelled `local`. A byte comparison here drops nothing from such a chain
        // and the squatted row is found anyway.
        //
        // The chain can never be emptied by this, and that invariant rests on the
        // two comparisons being identical: the bare segment IN ANY SPELLING is
        // refused above, so a surviving candidate is either deeper than one
        // segment — leaving at least its own entry — or a single segment that
        // does not fold onto the reserved one. Make one of the two byte-exact and
        // the other not, and `holes(0)` renders `IN ()`, which the caller
        // receives as `INTERNAL "storage error"`.
        let chain: Vec<&str> = path::ancestors(&req.candidate_path)
            .into_iter()
            .filter(|ancestor| !ancestor.eq_ignore_ascii_case(path::RESERVED_ROOT))
            .collect();
        let user = req.scope.as_ref().map_or("", |s| s.user_id.as_str());
        let mut conn = Pooled::acquire(&self.pool, deadline).await?;
        let found = ancestor_rows(conn.conn(), &chain, user).await?;

        let best = deepest(&found, &req.candidate_path)?;
        let Walked {
            matched,
            resolved,
            status,
            via_alias,
            source_repo,
            id,
        } = best;
        // ASCII CASE IS FOLDED HERE FOR THE THIRD TIME IN THIS RESOLUTION, AND
        // ALL THREE MUST STAY THE SAME COMPARISON — the reserved-segment refusal
        // above, the chain filter above, and this. `matched` is a value the
        // ENGINE selected, under `utf8mb4_general_ci` (`crate::schema`
        // declares it in migration 4), so the row it names may be spelled in a
        // different ASCII case than the candidate that found it. A byte
        // comparison then answers `exact: false` about a row the engine matched
        // EXACTLY.
        //
        // THAT WRONG ANSWER IS A DEAD END RATHER THAN A COSMETIC DEFECT. The
        // caller surfaces `exact: false` as a D39 notice naming the id to
        // register (D52), and registering it changes nothing: `RegisterProject`
        // answers an own private path OK with the row this matched (ADR-1767)
        // and an org path `FAILED_PRECONDITION` (ADR-0936), so the notice
        // returns on the next resolve, for ever.
        //
        // The fold is exactly as wide as the engine's and no wider: `validate`
        // admits only `[A-Za-z0-9._-]`, and within that alphabet ASCII case is
        // the whole of what this collation folds (measured — `-`, `.` and `_`
        // each compare equal to nothing but themselves), and migration 4 is what
        // makes that collation the schema's rather than the server's.
        let exact = matched.eq_ignore_ascii_case(&req.candidate_path);
        Ok(ResolveProjectResponse {
            resolved_path: resolved.clone(),
            exact,
            // The contract scopes this to the CANDIDATE — "set when
            // candidate_path matched an alias rather than a live path" — so an
            // ANCESTOR reached through an alias does not set it. When `exact` is
            // false the candidate matched nothing at all, and reporting that it
            // matched an alias would be a statement about a different path than
            // the one the caller sent.
            via_alias: exact && *via_alias == 1,
            status: *status as i32,
            // **THE RESOLVED ROW'S VALUE, NEVER THE CANDIDATE'S, and that
            // distinction is the whole point of the field.** When an
            // unregistered path resolves UPWARD to its nearest registered
            // ancestor (D52 as amended by D53), the ANCESTOR is the row that
            // governs the candidate — so the ancestor's `source_repo` names the
            // repository whose PR flow a caller must open a pull request
            // against. `candidate_path` names nothing registered at all in that
            // case, and a repository derived from it would be a repository that
            // does not exist. `best` is the row the walk selected, so this is
            // the ancestor's column and not the candidate's string.
            //
            // **`NULL` BECOMES `""`, AND THE CONTRACT IS THAT EMPTY MEANS
            // ABSENT.** `ck_project_class` (`crate::schema`, migration 4) makes
            // `source_repo` NULL for every PRIVATE-class row — a `local/...`
            // project carries `owner_user_id` instead — and proto3 gives a bare
            // `string` no presence bit, so absence has no other spelling on the
            // wire. The field comment in `yadgar/project/v1` states it from the
            // other side: a consumer MUST read empty as absent and MUST NOT
            // interpolate it into prose. No sentinel is invented here; a
            // sentinel would be a value a consumer could print.
            source_repo: source_repo.clone().unwrap_or_default(),
            id: id.clone(),
        })
    }

    /// One project, by its canonical path or by a former one.
    ///
    /// **AN ALIAS RESOLVES HERE; AN ANCESTOR DOES NOT.** That is the whole
    /// difference between this rpc and [`ProjectDb::resolve`], and it is a line
    /// worth being able to state: `Get` answers "what is the project this path
    /// names", and a former path still names it (D53) — every record written
    /// before a rename carries the old path, so a consumer reading one of those
    /// would otherwise need two calls to display the project it belongs to. An
    /// ANCESTOR names a DIFFERENT project, so answering with it would be a
    /// substitution rather than a lookup; that judgement belongs to `Resolve`,
    /// which reports it in `exact`.
    ///
    /// The response carries the canonical `path` and every alias, so a caller
    /// that arrived by an old path can see which one it reached.
    pub(crate) async fn get(
        &self,
        req: GetProjectRequest,
        deadline: Deadline,
    ) -> Result<GetProjectResponse, Status> {
        path::validate("path", &req.path)?;

        // AUDIT: the interpolation is this module's own column list; every
        // caller value is a bound parameter.
        // PER CALLER (ADR-1781): org rows and the caller's own, for live names
        // and aliases alike. Two rows at the best rank are refused, as in
        // `resolve`.
        let user = req.scope.as_ref().map_or("", |s| s.user_id.as_str());
        let sql = format!(
            "SELECT {COLUMNS}, CASE WHEN path = ? THEN 0 ELSE 1 END AS rank_ FROM project
              WHERE owner_key IN ('', ?)
                AND (path = ?
                     OR id IN (SELECT a.project_id FROM project_alias a
                                WHERE a.alias_path = ? AND a.owner_key = project.owner_key))
              ORDER BY rank_
              LIMIT 2"
        );
        let mut conn = Pooled::acquire(&self.pool, deadline).await?;
        let rows = sqlx::query(sqlx::AssertSqlSafe(sql))
            .bind(&req.path)
            .bind(user)
            .bind(&req.path)
            .bind(&req.path)
            .fetch_all(conn.conn())
            .await
            .map_err(internal)?;
        let rank = |r: &sqlx::mysql::MySqlRow| r.try_get::<i64, _>("rank_").map_err(internal);
        let row = match rows.as_slice() {
            [] => Err(Status::not_found(format!(
                "no project is registered at {:?} for you, and it is not a former path of one",
                req.path
            ))),
            [one] => Ok(one),
            [a, b, ..] if rank(a)? == rank(b)? => Err(crate::write::ambiguous(&req.path)),
            [a, ..] => Ok(a),
        }?;

        let project = Self::with_aliases(conn.conn(), vec![row_to_project(row)?]).await?;
        let project = Self::with_grants(conn.conn(), project).await?;
        Ok(GetProjectResponse {
            project: project.into_iter().next(),
        })
    }

    pub(crate) async fn list(
        &self,
        req: ListProjectsRequest,
        deadline: Deadline,
    ) -> Result<ListProjectsResponse, Status> {
        let limit = page_size(req.page_size);
        let status = status_filter(req.status)?;

        // AUDIT: the interpolations are this module's own column list and
        // predicate; every caller value is a bound parameter.
        let mut sql = format!("SELECT {COLUMNS} FROM project WHERE 1 = 1");
        if !req.under_path.is_empty() {
            path::validate("under_path", &req.under_path)?;
            // The subtree INCLUDES the named project itself, which is the
            // reading D53 gives: a query at `<root>/wfm` sees `<root>/wfm` and
            // every descendant. The equality arm is what makes that true — the
            // LIKE pattern alone matches only what is strictly beneath.
            sql.push_str(&format!(" AND (path = ? OR path LIKE ? {ESCAPE})"));
        }
        if status.is_some() {
            sql.push_str(" AND status = ?");
        }
        if !req.page_token.is_empty() {
            // Keyset, not OFFSET, so a row is neither skipped nor repeated when
            // the registry changes between pages. The key is (path, owner_key),
            // which `uq_project_owner_path` makes unique: since ADR-1781 two
            // owners may hold one name, and a key on `path` alone would skip
            // the second of them at a page boundary.
            sql.push_str(" AND (path, owner_key) > (?, ?)");
        }
        // One more than asked for, purely to learn whether a next page exists.
        // Returning a token unconditionally would read as "there is more" on the
        // final page and cost the caller a round trip to find out otherwise.
        sql.push_str(" ORDER BY path, owner_key LIMIT ?");

        let mut query = sqlx::query(sqlx::AssertSqlSafe(sql));
        if !req.under_path.is_empty() {
            query = query.bind(&req.under_path).bind(subtree(&req.under_path));
        }
        if let Some(status) = status {
            query = query.bind(status as i8);
        }
        if !req.page_token.is_empty() {
            // `<path> <owner_key>`; a path holds no space. A token without one
            // is the old shape, a path alone, and means the org partition.
            let (after, owner) = req
                .page_token
                .split_once(' ')
                .unwrap_or((req.page_token.as_str(), ""));
            query = query.bind(after.to_string()).bind(owner.to_string());
        }
        let mut conn = Pooled::acquire(&self.pool, deadline).await?;
        let mut rows = query
            .bind(i64::from(limit) + 1)
            .fetch_all(conn.conn())
            .await
            .map_err(internal)?;

        let more = rows.len() > limit as usize;
        rows.truncate(limit as usize);
        let projects = rows
            .iter()
            .map(row_to_project)
            .collect::<Result<Vec<_>, _>>()?;
        let projects = Self::with_aliases(conn.conn(), projects).await?;
        let projects = Self::with_grants(conn.conn(), projects).await?;

        let next_page_token = match projects.last() {
            Some(last) if more => {
                let owner = last.meta.as_ref().map_or("", |m| m.owner_user_id.as_str());
                format!("{} {owner}", last.path)
            }
            _ => String::new(),
        };
        Ok(ListProjectsResponse {
            projects,
            next_page_token,
        })
    }

    /// Fill in `Project.aliases` for a whole page, in ONE statement.
    ///
    /// **THIS EXISTS BECAUSE THE ALTERNATIVE HAS ALREADY SHIPPED IN THIS ESTATE
    /// ONCE.** `task-db`'s migration 2 records it: the contract carried `tags`
    /// and `links` from its first tag, the store had neither, "so `row_to_task`
    /// returned an empty vec for each and a caller's tags vanished without a
    /// word". A repeated field that no read path fills is invisible — it decodes
    /// as empty, which is a legal value, so nothing anywhere reports a problem.
    /// Every path that returns a `Project` goes through here.
    ///
    /// A second statement rather than a join or a `GROUP_CONCAT`: a join
    /// multiplies the page by the alias count and `row_to_project` would then
    /// have to de-duplicate it, and `GROUP_CONCAT` invents a separator that a
    /// path could contain and silently truncates at `group_concat_max_len`.
    async fn with_aliases(
        conn: &mut MySqlConnection,
        mut projects: Vec<Project>,
    ) -> Result<Vec<Project>, Status> {
        if projects.is_empty() {
            return Ok(projects);
        }
        let ids: Vec<String> = projects
            .iter()
            .filter_map(|p| p.meta.as_ref().map(|m| m.id.clone()))
            .collect();
        if ids.is_empty() {
            return Ok(projects);
        }

        // AUDIT: the interpolation is a count of `?` placeholders; every value
        // is bound. ORDER BY so that a page renders the same twice — an
        // unordered repeated field makes an otherwise identical response differ
        // between calls.
        let sql = format!(
            "SELECT project_id, alias_path FROM project_alias
              WHERE project_id IN ({}) ORDER BY alias_path",
            holes(ids.len())
        );
        let mut query = sqlx::query_as::<_, (String, String)>(sqlx::AssertSqlSafe(sql));
        for id in &ids {
            query = query.bind(id);
        }
        let pairs = query.fetch_all(conn).await.map_err(internal)?;

        for project in &mut projects {
            let Some(id) = project.meta.as_ref().map(|m| m.id.as_str()) else {
                continue;
            };
            project.aliases = pairs
                .iter()
                .filter(|(project_id, _)| project_id == id)
                .map(|(_, alias)| alias.clone())
                .collect();
        }
        Ok(projects)
    }
}

/// The two-arm walk, in one round trip, as the statement and its binds.
///
/// ONE ROUND TRIP FOR THE WHOLE WALK. A loop that queries per level costs
/// a round trip per path segment on the hottest rpc in the estate, and
/// its levels are not independent — a concurrent rename between two of
/// them would let the walk step over a live parent. One statement sees
/// one snapshot.
///
/// **PER CALLER**: both arms keep org rows (`owner_key = ''`) and `user`'s
/// own; an empty `user` (no Scope) keeps org rows only (ADR-1781). An alias
/// whose owner is not its row's owner is a store defect and matches nobody.
///
/// **`source_repo` IS SELECTED FROM `p` IN BOTH ARMS, AND THE SECOND ARM IS THE
/// ONE THAT GETS FORGOTTEN.** The alias arm already joins `project`, so the
/// column is reachable there and is read from the same table — an alias-matched
/// row must carry the value of the LIVE row it resolves to, because that row is
/// the one whose PR flow governs the path. `project_alias` holds no such column
/// and must never grow one: a second copy is the two-facts-that-drift shape
/// ADR-0569 rejects. `tests/resolve.rs` asserts the alias arm separately for
/// exactly this reason; editing one arm and not the other compiles.
///
/// AUDIT: the interpolations are this module's own column list and a
/// count of `?` placeholders; every caller value is a bound parameter.
///
/// LIFTED OUT OF `resolve` WHOLE, so the AUDIT note above covers a body that
/// is nothing but the statement and the values bound into it. The three ASCII
/// case-folds this resolution must keep identical are NOT split by it: the
/// chain filter and the `exact` check are both still in `resolve`, and the
/// third is `path::refuse_reserved_root`.
async fn ancestor_rows(
    conn: &mut MySqlConnection,
    chain: &[&str],
    user: &str,
) -> Result<Vec<Walked>, Status> {
    let holes = holes(chain.len());
    let sql = format!(
        "SELECT p.path AS matched, p.path AS resolved, p.status AS status,
                CAST(0 AS SIGNED) AS via_alias, p.source_repo AS source_repo, p.id AS id
           FROM project p
          WHERE p.path IN ({holes}) AND p.owner_key IN ('', ?)
          UNION ALL
         SELECT a.alias_path AS matched, p.path AS resolved, p.status AS status,
                CAST(1 AS SIGNED) AS via_alias, p.source_repo AS source_repo, p.id AS id
           FROM project_alias a
           JOIN project p ON p.id = a.project_id AND p.owner_key = a.owner_key
          WHERE a.alias_path IN ({holes}) AND a.owner_key IN ('', ?)"
    );
    let mut query = sqlx::query_as::<_, Walked>(sqlx::AssertSqlSafe(sql));
    for arm in [chain, chain] {
        for candidate in arm {
            query = query.bind(*candidate);
        }
        query = query.bind(user);
    }
    query.fetch_all(conn).await.map_err(internal)
}

/// THE DEEPEST MATCH WINS, and the ancestor chain is a chain of strict
/// prefixes, so the longest `matched` IS the deepest. A live path beats an alias
/// at the same depth: the write path refuses a registration that collides with
/// an alias, so the tie should be unreachable, and a deterministic answer is what
/// stops an unreachable case from becoming a coin-flip if it ever becomes
/// reachable.
///
/// **TWO ROWS AT THE BEST RANK** (an org row and an own row of one name) are
/// unreachable through R2 and the sync guards. If a store holds them anyway,
/// this refuses rather than picks one: the gateway fails closed on the same case
/// (`PROJECT_AMBIGUOUS`).
fn deepest<'a>(found: &'a [Walked], candidate: &str) -> Result<&'a Walked, Status> {
    let rank = |w: &Walked| (w.matched.len(), -w.via_alias);
    let best = found.iter().max_by_key(|w| rank(w)).ok_or_else(|| {
        crate::write::not_in_scope(format!(
            "no registered project matches {candidate:?} or any ancestor of it for you. Nothing \
             is ever auto-created here: registration is an administrative act, through GitOps \
             or the CLI, and never an agent operation (D52). Register the path, or a parent of \
             it, and retry"
        ))
    })?;
    if found
        .iter()
        .any(|w| rank(w) == rank(best) && w.id != best.id)
    {
        return Err(crate::write::ambiguous(candidate));
    }
    Ok(best)
}

/// One row the walk found: `matched` is what was found, `resolved` is the live
/// name it names, and the two differ exactly when an alias was followed.
#[derive(sqlx::FromRow)]
struct Walked {
    matched: String,
    resolved: String,
    status: i8,
    via_alias: i64,
    source_repo: Option<String>,
    id: String,
}

/// A page size the caller did not set is 0, which would return nothing and look
/// like an empty registry. Bounded above as well (D56).
fn page_size(requested: i32) -> i32 {
    match requested {
        n if n <= 0 => DEFAULT_PAGE,
        n if n > MAX_PAGE => MAX_PAGE,
        n => n,
    }
}

/// ABSENT means every status; PRESENT-AND-UNSPECIFIED is refused.
///
/// The field is `optional`, so proto3 gives it explicit presence and the two are
/// distinguishable on the wire — which is what makes refusing the second
/// possible at all. A caller that deliberately sent `PROJECT_STATUS_UNSPECIFIED`
/// asked for something, and answering it with "every status" would silently
/// widen a filter rather than report that it named nothing. Same reasoning
/// `ListTasks` gives for refusing an unrecognised `TaskStatus`: a page that
/// answers a question the caller did not ask still looks authoritative.
fn status_filter(requested: Option<i32>) -> Result<Option<ProjectStatus>, Status> {
    let Some(value) = requested else {
        return Ok(None);
    };
    match ProjectStatus::try_from(value) {
        Ok(ProjectStatus::Unspecified) => Err(Status::invalid_argument(
            "status was sent as PROJECT_STATUS_UNSPECIFIED, which names no status. Omit the \
             field to list every status",
        )),
        Ok(status) => Ok(Some(status)),
        Err(_) => Err(Status::invalid_argument(format!(
            "{value} is not a ProjectStatus"
        ))),
    }
}
