//! What a PostgreSQL server can do, by its release (K84).
//!
//! One engine covers PostgreSQL 9.1 to the newest release: the server's
//! `server_version_num`, read at connect, decides which catalog columns,
//! functions and statement options Kerno uses. Every version check of the
//! driver is here, as a named fact, so the code that adapts says what it
//! needs rather than a number. The releases are those of the PostgreSQL
//! documentation's release notes and catalog chapters; DBeaver's model
//! (`ext.postgresql/.../model/PostgreServerExtensionBase.java`, its
//! `isServerVersionAtLeast` gates) was read to check that none is missing.

/// A server version as [`kerno_core::schema::ServerInfo`] holds it:
/// `(9, 6, 24)` up to 9.6, `(12, 22, 0)` from 10 on.
pub(crate) type Version = (u32, u32, u32);

/// The oldest release Kerno connects to. 9.0 has no collations, no
/// extensions and no `client_hostname`, which every listing reads.
pub(crate) const OLDEST: Version = (9, 1, 0);

/// A release as people write it: `9.1`, `12`.
fn release((major, minor, _): Version) -> String {
    if major >= 10 {
        major.to_string()
    } else {
        format!("{major}.{minor}")
    }
}

/// The features that came with a release, for one server.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct Capabilities {
    /// The server's version, for the messages that name it.
    pub(crate) version: Version,
}

impl Capabilities {
    /// A server of this version.
    pub(crate) const fn of(version: Version) -> Self {
        Self { version }
    }

    /// The newest server: what Kerno writes for a connection it has not
    /// opened (offline previews, the app's own SQL).
    pub(crate) const fn current() -> Self {
        Self::of((u32::MAX, 0, 0))
    }

    /// Whether the server is `at` or later.
    pub(crate) fn from(&self, at: Version) -> bool {
        self.version >= at
    }

    /// The server as people name it: `PostgreSQL 9.2.23`, `PostgreSQL 12.22`.
    pub(crate) fn server(&self) -> String {
        match self.version {
            (major, minor, _) if major >= 10 => format!("PostgreSQL {major}.{minor}"),
            (major, minor, patch) => format!("PostgreSQL {major}.{minor}.{patch}"),
        }
    }

    /// `"<what> needs PostgreSQL <first> or later; this server is
    /// PostgreSQL <x>."`, for a feature the server lacks.
    pub(crate) fn needs(&self, what: &str, first: Version) -> String {
        format!(
            "{what} needs PostgreSQL {} or later; this server is {}.",
            release(first),
            self.server()
        )
    }

    /// `Error::Unsupported` with [`Self::needs`] unless the server is
    /// `first` or later.
    pub(crate) fn require(&self, what: &str, first: Version) -> kerno_core::Result<()> {
        if self.from(first) {
            Ok(())
        } else {
            Err(kerno_core::Error::Unsupported(self.needs(what, first)))
        }
    }

    // 9.2 ---------------------------------------------------------------

    /// The `json` type and the range types (`pg_range`).
    pub(crate) fn json_and_ranges(&self) -> bool {
        self.from((9, 2, 0))
    }

    /// The `smallserial` type.
    pub(crate) fn smallserial(&self) -> bool {
        self.from((9, 2, 0))
    }

    /// `pg_stat_activity.pid`, `state` and `query`; `procpid` and
    /// `current_query` before.
    pub(crate) fn activity_state(&self) -> bool {
        self.from((9, 2, 0))
    }

    // 9.3 ---------------------------------------------------------------

    /// Materialized views (`relkind 'm'`, `relispopulated`).
    pub(crate) fn materialized_views(&self) -> bool {
        self.from((9, 3, 0))
    }

    /// `LATERAL` and `pg_identify_object`, which the reads of what a change
    /// reaches are written with.
    pub(crate) fn object_identity(&self) -> bool {
        self.from((9, 3, 0))
    }

    // 9.4 ---------------------------------------------------------------

    /// The `jsonb` type.
    pub(crate) fn jsonb(&self) -> bool {
        self.from((9, 4, 0))
    }

    // 9.5 ---------------------------------------------------------------

    /// Row-level security: `relrowsecurity`, `rolbypassrls`.
    pub(crate) fn row_security(&self) -> bool {
        self.from((9, 5, 0))
    }

    /// `IMPORT FOREIGN SCHEMA`.
    pub(crate) fn import_foreign_schema(&self) -> bool {
        self.from((9, 5, 0))
    }

    /// `pg_settings.pending_restart`.
    pub(crate) fn pending_restart(&self) -> bool {
        self.from((9, 5, 0))
    }

    // 9.6 ---------------------------------------------------------------

    /// `pg_stat_activity.wait_event` and `pg_blocking_pids()`; a `waiting`
    /// flag before.
    pub(crate) fn wait_events(&self) -> bool {
        self.from((9, 6, 0))
    }

    // 10 ----------------------------------------------------------------

    /// Identity columns (`attidentity`).
    pub(crate) fn identity_columns(&self) -> bool {
        self.from((10, 0, 0))
    }

    /// Declarative partitions: `relispartition`, `relpartbound`,
    /// `pg_get_partkeydef`.
    pub(crate) fn partitions(&self) -> bool {
        self.from((10, 0, 0))
    }

    /// `pg_sequences` and `CREATE SEQUENCE … AS <type>`.
    pub(crate) fn sequence_catalog(&self) -> bool {
        self.from((10, 0, 0))
    }

    /// `pg_stat_activity.backend_type`: before it every row of a database
    /// is a client's.
    pub(crate) fn backend_type(&self) -> bool {
        self.from((10, 0, 0))
    }

    /// `pg_collation.collprovider`: before it every collation is libc's.
    pub(crate) fn collation_provider(&self) -> bool {
        self.from((10, 0, 0))
    }

    /// `ALTER TYPE … RENAME VALUE`.
    pub(crate) fn rename_enum_value(&self) -> bool {
        self.from((10, 0, 0))
    }

    // 11 ----------------------------------------------------------------

    /// Procedures and `pg_proc.prokind` (`proisagg` / `proiswindow`
    /// before).
    pub(crate) fn prokind(&self) -> bool {
        self.from((11, 0, 0))
    }

    /// `pg_constraint.conparentid`: a partition's copy of its parent's
    /// constraint.
    pub(crate) fn constraint_parents(&self) -> bool {
        self.from((11, 0, 0))
    }

    /// `pg_index.indnkeyatts` (`INCLUDE` columns); `indnatts` before.
    pub(crate) fn index_include(&self) -> bool {
        self.from((11, 0, 0))
    }

    // 12 ----------------------------------------------------------------

    /// Generated columns (`attgenerated`).
    pub(crate) fn generated_columns(&self) -> bool {
        self.from((12, 0, 0))
    }

    // 13 ----------------------------------------------------------------

    /// Trusted extensions (`pg_available_extension_versions.trusted`).
    pub(crate) fn trusted_extensions(&self) -> bool {
        self.from((13, 0, 0))
    }

    // 14 ----------------------------------------------------------------

    /// `pg_locks.waitstart`, when a waiting lock started waiting.
    pub(crate) fn lock_wait_start(&self) -> bool {
        self.from((14, 0, 0))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Each fact starts at the release that brought it, not one release
    /// earlier: 9.x boundaries against the last patch of the release
    /// before, 10+ against the last 9.6.
    #[test]
    fn each_fact_starts_at_its_release() {
        type Fact = fn(&Capabilities) -> bool;
        let boundaries: [(&str, Fact, Version, Version); 22] = [
            ("json", |c| c.json_and_ranges(), (9, 2, 0), (9, 1, 24)),
            ("activity", |c| c.activity_state(), (9, 2, 0), (9, 1, 24)),
            ("smallserial", |c| c.smallserial(), (9, 2, 0), (9, 1, 24)),
            (
                "matviews",
                |c| c.materialized_views(),
                (9, 3, 0),
                (9, 2, 24),
            ),
            (
                "object identity",
                |c| c.object_identity(),
                (9, 3, 0),
                (9, 2, 24),
            ),
            ("jsonb", |c| c.jsonb(), (9, 4, 0), (9, 3, 25)),
            ("rls", |c| c.row_security(), (9, 5, 0), (9, 4, 26)),
            ("restart", |c| c.pending_restart(), (9, 5, 0), (9, 4, 26)),
            (
                "import",
                |c| c.import_foreign_schema(),
                (9, 5, 0),
                (9, 4, 26),
            ),
            ("waits", |c| c.wait_events(), (9, 6, 0), (9, 5, 25)),
            ("identity", |c| c.identity_columns(), (10, 0, 0), (9, 6, 24)),
            ("partitions", |c| c.partitions(), (10, 0, 0), (9, 6, 24)),
            (
                "sequences",
                |c| c.sequence_catalog(),
                (10, 0, 0),
                (9, 6, 24),
            ),
            ("backend", |c| c.backend_type(), (10, 0, 0), (9, 6, 24)),
            (
                "provider",
                |c| c.collation_provider(),
                (10, 0, 0),
                (9, 6, 24),
            ),
            (
                "enum rename",
                |c| c.rename_enum_value(),
                (10, 0, 0),
                (9, 6, 24),
            ),
            ("prokind", |c| c.prokind(), (11, 0, 0), (10, 23, 0)),
            (
                "conparentid",
                |c| c.constraint_parents(),
                (11, 0, 0),
                (10, 23, 0),
            ),
            ("include", |c| c.index_include(), (11, 0, 0), (10, 23, 0)),
            (
                "generated",
                |c| c.generated_columns(),
                (12, 0, 0),
                (11, 22, 0),
            ),
            (
                "trusted",
                |c| c.trusted_extensions(),
                (13, 0, 0),
                (12, 22, 0),
            ),
            (
                "waitstart",
                |c| c.lock_wait_start(),
                (14, 0, 0),
                (13, 21, 0),
            ),
        ];
        for (name, fact, first, before) in boundaries {
            assert!(fact(&Capabilities::of(first)), "{name} at {first:?}");
            assert!(!fact(&Capabilities::of(before)), "{name} at {before:?}");
            assert!(fact(&Capabilities::current()), "{name} on a current server");
        }
    }

    /// The server and the release it needs, as people write them.
    #[test]
    fn a_missing_feature_names_both_releases() {
        assert_eq!(
            Capabilities::of((9, 2, 23)).needs("A materialized view", (9, 3, 0)),
            "A materialized view needs PostgreSQL 9.3 or later; this server is PostgreSQL 9.2.23."
        );
        assert_eq!(
            Capabilities::of((12, 22, 0)).needs("Waiting time", (14, 0, 0)),
            "Waiting time needs PostgreSQL 14 or later; this server is PostgreSQL 12.22."
        );
        // The app recognises these sentences by this part.
        assert!(
            Capabilities::of((9, 1, 24))
                .needs("x", (9, 2, 0))
                .contains(kerno_core::error::LATER_RELEASE)
        );
        assert!(Capabilities::of((9, 6, 24)).require("x", (9, 6, 0)).is_ok());
        assert!(matches!(
            Capabilities::of((9, 5, 25)).require("x", (9, 6, 0)),
            Err(kerno_core::Error::Unsupported(_))
        ));
    }
}
