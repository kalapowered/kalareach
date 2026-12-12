//! Optional catalogue history. The independent decision in settings survives a stale row.
//! A trigger never needs the optional table to let an owner manage a package.

use kr_plugin_sdk::bundle::BundledPackage;
use rusqlite::{Connection, OptionalExtension, Transaction, TransactionBehavior, params};

use super::{Changes, Db, Records, SCHEMA_VERSION, SETUP_SCHEMA_VERSION, SetupHistory, failed};
use crate::{CatalogueResult, EnrolmentKey, EnvironmentId, Installation, PayloadDigest, PluginId};

const HISTORY: &[(&str, &str)] = &[
    ("setup_history", "CREATE TABLE setup_history (
    environment_id TEXT NOT NULL,
    plugin_id TEXT NOT NULL,
    enrolment_key TEXT NOT NULL,
    package_digest TEXT NOT NULL,
    seeded INTEGER NOT NULL,
    PRIMARY KEY (environment_id, plugin_id)
) STRICT"),
    ("setup_insert", "CREATE TRIGGER setup_insert AFTER INSERT ON installations BEGIN
    DELETE FROM settings WHERE name='setup:pending';
    INSERT INTO settings VALUES ('setup:decision:' || NEW.environment_id || ':' || NEW.plugin_id, 'changed')
    ON CONFLICT(name) DO UPDATE SET value = 'changed';
END"),
    ("setup_update", "CREATE TRIGGER setup_update AFTER UPDATE ON installations BEGIN
    INSERT INTO settings VALUES ('setup:decision:' || OLD.environment_id || ':' || OLD.plugin_id, 'changed'),
        ('setup:decision:' || NEW.environment_id || ':' || NEW.plugin_id, 'changed')
    ON CONFLICT(name) DO UPDATE SET value = 'changed';
END"),
    ("setup_delete", "CREATE TRIGGER setup_delete AFTER DELETE ON installations BEGIN
    INSERT INTO settings VALUES ('setup:decision:' || OLD.environment_id || ':' || OLD.plugin_id, 'changed')
    ON CONFLICT(name) DO UPDATE SET value = 'changed';
END"),
    ("setup_enrolment", "CREATE TRIGGER setup_enrolment AFTER DELETE ON enrolments
WHEN OLD.repository_id = 'official' BEGIN
    UPDATE settings SET value = 'retired' WHERE name = 'setup:origin';
END"),
    ("setup_replacement", "CREATE TRIGGER setup_replacement AFTER INSERT ON enrolments BEGIN
    DELETE FROM settings WHERE name='setup:pending';
    UPDATE settings SET value = 'retired' WHERE name = 'setup:origin' AND
        (NEW.repository_id = 'official' OR NEW.enrolment_key = (SELECT value FROM settings WHERE name = 'setup:key'));
END"),
    ("setup_change", "CREATE TRIGGER setup_change AFTER UPDATE OF enrolment_key, repository_id, pinned_generation,
    kind, metadata_url, targets_url, ceiling, budgets, root ON enrolments
WHEN OLD.repository_id = 'official' OR NEW.repository_id = 'official'
    OR NEW.enrolment_key = (SELECT value FROM settings WHERE name = 'setup:key') BEGIN
    UPDATE settings SET value = 'retired' WHERE name = 'setup:origin';
END"),
    ("setup_mark", "CREATE TRIGGER setup_mark AFTER INSERT ON settings
WHEN NEW.name GLOB 'seeded:*' BEGIN
    UPDATE settings SET value = 'retired' WHERE name = 'setup:origin';
END"),
    ("setup_remark", "CREATE TRIGGER setup_remark AFTER UPDATE ON settings
WHEN OLD.name GLOB 'seeded:*' OR NEW.name GLOB 'seeded:*' BEGIN
    UPDATE settings SET value = 'retired' WHERE name = 'setup:origin';
END"),
    ("setup_unmark", "CREATE TRIGGER setup_unmark AFTER DELETE ON settings
WHEN OLD.name GLOB 'seeded:*' OR OLD.name GLOB 'setup:decision:*' BEGIN
    UPDATE settings SET value = 'retired' WHERE name = 'setup:origin';
END"),
];

fn intact(connection: &Connection) -> rusqlite::Result<bool> {
    let mut statement = connection
        .prepare("SELECT count(*) = 1 FROM main.sqlite_schema WHERE name = ?1 AND sql = ?2")?;
    for &(name, sql) in HISTORY {
        if !statement.query_row([name, sql], |row| row.get::<_, bool>(0))? {
            return Ok(false);
        }
    }
    let triggers: i64 = connection.query_row(
        "SELECT count(*) FROM main.sqlite_schema WHERE type='trigger'",
        [],
        |row| row.get(0),
    )?;
    Ok(usize::try_from(triggers) == Ok(HISTORY.len() - 1))
}

/// Whether this catalogue needs a reader that understands package setup.
///
/// # Errors
///
/// Returns a SQLite error if the schema or settings cannot be read.
pub fn has_setup_state(connection: &Connection) -> rusqlite::Result<bool> {
    let (objects, settings): (bool, bool) = connection.query_row(
        "SELECT EXISTS(SELECT 1 FROM main.sqlite_schema WHERE name GLOB 'setup_*'),
            EXISTS(SELECT 1 FROM main.sqlite_schema WHERE name='settings' AND type='table')",
        [],
        |row| Ok((row.get(0)?, row.get(1)?)),
    )?;
    if objects || !settings {
        return Ok(objects);
    }
    connection.query_row(
        "SELECT EXISTS(SELECT 1 FROM main.settings WHERE name GLOB 'setup:*')",
        [],
        |row| row.get(0),
    )
}

// A downgrade by a connected old writer or damage to optional objects must not grant
// a second first start. Retire proof and detach broken dependencies, under the write lock.
pub(super) fn reconcile(
    tx: &Transaction<'_>,
    allocation: Option<&Allocation>,
) -> rusqlite::Result<bool> {
    let version: i64 = tx.pragma_query_value(None, "user_version", |row| row.get(0))?;
    if !(super::OLDEST_SCHEMA_VERSION..=SCHEMA_VERSION).contains(&version) {
        return Err(rusqlite::Error::InvalidQuery);
    }
    let downgraded = version < SETUP_SCHEMA_VERSION;
    if downgraded {
        if !has_setup_state(tx)? {
            return Ok(false);
        }
        tx.pragma_update(None, "user_version", SETUP_SCHEMA_VERSION)?;
    } else if intact(tx)? {
        return Ok(false);
    }
    // The catalogue owns this schema. No other persistent triggers belong to these tables.
    // Quote names from sqlite_schema even when a damaged trigger has an unexpected name.
    let drops = tx.prepare(
        r#"SELECT 'DROP TRIGGER main."' || replace(name, '"', '""') || '"'
           FROM main.sqlite_schema WHERE type='trigger' AND
           (tbl_name IN ('installations','enrolments','settings','setup_history') OR name GLOB 'setup_*')"#)?
        .query_map([], |row| row.get::<_,String>(0))?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    for sql in &drops {
        tx.execute(sql, [])?;
    }
    // A substitute table can hold a foreign key which blocks an uninstall.
    let incompatible: bool = tx.query_row(
        "SELECT EXISTS(SELECT 1 FROM main.sqlite_schema WHERE type='table'
         AND name='setup_history' COLLATE NOCASE AND sql IS NOT ?1)",
        [HISTORY[0].1],
        |row| row.get(0),
    )?;
    if incompatible {
        tx.execute("DROP TABLE main.setup_history", [])?;
    }
    let retired = tx.execute(
        "INSERT INTO settings VALUES ('setup:origin','retired')
        ON CONFLICT(name) DO UPDATE SET value='retired' WHERE value <> 'retired'",
        [],
    )?;
    if retired != 0
        && let Some(allocation) = allocation
        && allocation.current(tx)?
    {
        allocation.publish(tx)?;
    }
    Ok(retired != 0 || downgraded || incompatible || !drops.is_empty())
}

impl Db {
    // A failed owner action must not roll back the retirement of damaged evidence.
    // Release the lock only for a repair, then check the new snapshot under the lock.
    pub(super) fn locked_history(&self) -> CatalogueResult<Transaction<'_>> {
        let error = |source| failed(&self.path, &source);
        for _ in 0..2 {
            let tx = Transaction::new_unchecked(&self.connection, TransactionBehavior::Immediate)
                .map_err(error)?;
            if !reconcile(&tx, self.allocation.as_ref()).map_err(error)? {
                return Ok(tx);
            }
            tx.execute("UPDATE temp.changed SET id=0 WHERE id=1", [])
                .map_err(error)?;
            tx.commit().map_err(error)?;
        }
        Err(crate::CatalogueError::StorageUnavailable {
            detail: "the catalogue format changed during recovery".to_owned(),
        })
    }
}

fn decision(environment: EnvironmentId, plugin: &PluginId) -> String {
    format!("setup:decision:{environment}:{plugin}")
}

impl Records<'_> {
    fn continuous(&self, environment: EnvironmentId) -> CatalogueResult<bool> {
        let Some(allocation) = self.allocation.filter(|a| a.id == environment) else {
            return Ok(false);
        };
        allocation
            .current(self.transaction)
            .map_err(|source| self.failure(&source))
    }

    fn tracking(&self, environment: EnvironmentId, key: &EnrolmentKey) -> CatalogueResult<bool> {
        if !self.continuous(environment)?
            || !(SETUP_SCHEMA_VERSION..=SCHEMA_VERSION).contains(&self.format()?)
            || !intact(self.transaction).map_err(|source| self.failure(&source))?
        {
            return Ok(false);
        }
        self.transaction.query_row(
            "SELECT EXISTS(SELECT 1 FROM settings WHERE name='setup:origin' AND value=?1)
             AND EXISTS(SELECT 1 FROM settings WHERE name='setup:key' AND value=?2)
             AND EXISTS(SELECT 1 FROM settings WHERE name='seeded:' || ?2
                 AND value IN ('1','tester') AND value=(SELECT value FROM settings WHERE name='setup:lineage'))
             AND NOT EXISTS(SELECT 1 FROM settings WHERE name='removed:' || ?2 OR name='tester_left:' || ?2)",
             [environment.to_string(),key.to_string()],|row| row.get(0)).map_err(|source| self.failure(&source))
    }

    fn removed_here(&self, environment: EnvironmentId, plugin: &PluginId) -> CatalogueResult<bool> {
        self.transaction
            .query_row(
                "SELECT EXISTS(SELECT 1 FROM settings WHERE name=?1)",
                [crate::seed::uninstalled(environment, plugin)],
                |row| row.get(0),
            )
            .map_err(|source| self.failure(&source))
    }

    fn candidate(
        &self,
        environment: EnvironmentId,
        key: &EnrolmentKey,
        package: &BundledPackage,
    ) -> CatalogueResult<bool> {
        let plugin = &package.plugin_id;
        if self.setting(&format!("seed_installed:{plugin}"))?.is_some()
            || self.removed_here(environment, plugin)?
            || self.installation(environment, plugin)?.is_some()
        {
            return Ok(false);
        }
        match self.setting(&decision(environment,plugin))? {
            None => self.transaction.query_row(
                "SELECT NOT EXISTS(SELECT 1 FROM setup_history WHERE environment_id=?1 AND plugin_id=?2)",
                [environment.to_string(), plugin.to_string()], |row|row.get(0)
            ).map_err(|source|self.failure(&source)),
            Some(record) => {
                let Some(previous)=record.strip_prefix("0:").and_then(|hash|PayloadDigest::parse(hash).ok()) else {return Ok(false)};
                Ok(previous != package.manifest.digest && self.setup_history(environment,plugin,key,previous)? == Some(SetupHistory::NeverInstalled))
            }
        }
    }

    pub(crate) fn needs_tracking(
        &self,
        environment: EnvironmentId,
        key: &EnrolmentKey,
        packages: &[BundledPackage],
    ) -> CatalogueResult<bool> {
        if !self.tracking(environment, key)? {
            return Ok(false);
        }
        for package in packages {
            if self.candidate(environment, key, package)? {
                return Ok(true);
            }
        }
        Ok(false)
    }

    // Retirement and loss of the history table cannot turn a tester key into an owner key.
    pub(crate) fn tester_lineage(&self) -> CatalogueResult<Option<EnrolmentKey>> {
        let key = self
            .transaction
            .query_row(
                "SELECT value FROM settings WHERE name='setup:key' AND typeof(value)='text'
             AND EXISTS(SELECT 1 FROM settings WHERE name='setup:lineage' AND value='tester')",
                [],
                |row| Ok(row.get_ref(0)?.as_str().unwrap_or_default().to_owned()),
            )
            .optional()
            .map_err(|source| self.failure(&source))?;
        Ok(key.and_then(|value| EnrolmentKey::parse(&value).ok()))
    }

    pub(crate) fn unmarked_history(&self) -> CatalogueResult<bool> {
        self.transaction.query_row(
            "SELECT EXISTS(SELECT 1 FROM settings WHERE name='setup:lineage' AND value='1')
             AND EXISTS(SELECT 1 FROM settings WHERE name='seeded:' || (SELECT value FROM settings WHERE name='setup:key') AND value='1')
             AND NOT EXISTS(SELECT 1 FROM settings WHERE name GLOB 'tester_left:*'
                 OR (name GLOB 'seeded:*' AND value NOT IN ('1','development')))", [],|row|row.get(0)).map_err(|source|self.failure(&source))
    }

    /// Reads evidence only. The caller still checks trust, admission and owner authority.
    ///
    /// # Errors
    ///
    /// Returns a storage error if the catalogue cannot be read.
    pub fn setup_history(
        &self,
        environment: EnvironmentId,
        plugin: &PluginId,
        key: &EnrolmentKey,
        digest: PayloadDigest,
    ) -> CatalogueResult<Option<SetupHistory>> {
        if !self.tracking(environment, key)? || self.removed_here(environment, plugin)? {
            return Ok(None);
        }
        let state = self.transaction.query_row(
            "SELECT h.seeded FROM setup_history AS h
             JOIN enrolments AS e ON e.enrolment_key = h.enrolment_key
             LEFT JOIN installations AS i USING (environment_id, plugin_id)
             JOIN settings AS d ON d.name=?5 AND d.value=h.seeded || ':' || h.package_digest
             LEFT JOIN settings AS m ON m.name='seed_installed:' || h.plugin_id
             WHERE h.environment_id = ?1 AND h.plugin_id = ?2 AND h.enrolment_key = ?3
             AND h.package_digest = ?4 AND e.pinned_generation IS NULL AND e.repository_id = 'official'
             AND ((h.seeded = 0 AND i.plugin_id IS NULL AND m.name IS NULL) OR
                  (h.seeded = 1 AND m.value='installed' AND i.enrolment_key = ?3 AND i.package_digest = ?4
                   AND i.repository_id = e.repository_id AND i.enabled = 1 AND i.pinned = 0
                   AND i.granted = '[]'))",
            params![environment.to_string(), plugin.as_str(),key.as_str(),digest.to_string(),decision(environment,plugin)],
            |row| row.get::<_,i64>(0));
        Ok(match state {
            Ok(0) => Some(SetupHistory::NeverInstalled),
            Ok(1) => Some(SetupHistory::UntouchedSeed),
            _ => None,
        })
    }
}

impl Changes<'_> {
    pub(crate) fn start_history(&self, environment: EnvironmentId) -> CatalogueResult<bool> {
        let witnessed: bool = self.transaction.query_row(
            "SELECT EXISTS(SELECT 1 FROM temp.creation, pragma_data_version WHERE revision = data_version AND environment = ?1)
            AND EXISTS(SELECT 1 FROM settings WHERE name='setup:pending' AND value=?1)
            AND NOT EXISTS(SELECT 1 FROM enrolments)
            AND NOT EXISTS(SELECT 1 FROM installations)
            AND NOT EXISTS(SELECT 1 FROM retired_releases)
            AND NOT EXISTS(SELECT 1 FROM receipts)
            AND NOT EXISTS(SELECT 1 FROM settings WHERE name GLOB 'seeded:*' OR name GLOB 'removed:*'
                OR name GLOB 'seed_installed:*' OR name GLOB 'tester_left:*'
                OR (name GLOB 'setup:*' AND name NOT IN ('setup:pending','setup:checkpoint')))",
            [environment.to_string()], |row| row.get(0),
        ).map_err(|source| self.failure(&source))?;
        Ok(witnessed
            && self.continuous(environment)?
            && (SETUP_SCHEMA_VERSION..=SCHEMA_VERSION).contains(&self.format()?)
            && intact(self.transaction).map_err(|source| self.failure(&source))?)
    }

    pub(crate) fn track_packages(
        &self,
        environment: EnvironmentId,
        key: &EnrolmentKey,
        packages: &[BundledPackage],
    ) -> CatalogueResult<()> {
        if !self.tracking(environment, key)? {
            return Ok(());
        }
        for package in packages {
            let id = &package.plugin_id;
            let digest = package.manifest.digest;
            let name = decision(environment, id);
            if !self.candidate(environment, key, package)? {
                continue;
            }
            if self.execute(
                "INSERT INTO setup_history VALUES (?1, ?2, ?3, ?4, 0) ON CONFLICT(environment_id,plugin_id) DO UPDATE SET package_digest=excluded.package_digest",
                params![
                    environment.to_string(),
                    id.as_str(),
                    key.as_str(),
                    digest.to_string()
                ],
            )? == 1
            {
                self.put_setting(&name, &format!("0:{digest}"))?;
            }
        }
        Ok(())
    }

    pub(crate) fn install_seed(&self, installation: &Installation) -> CatalogueResult<()> {
        let env = installation.environment_id;
        let plugin = &installation.plugin_id;
        let digest = installation.package_digest;
        let prior = self.setup_history(env, plugin, &installation.enrolment, digest)?;
        self.install(installation)?;
        if prior == Some(SetupHistory::NeverInstalled) {
            self.execute(
                "UPDATE setup_history SET seeded=1 WHERE environment_id=?1 AND plugin_id=?2",
                params![env.to_string(), plugin.as_str()],
            )?;
            self.put_setting(&decision(env, plugin), &format!("1:{digest}"))?;
        }
        Ok(())
    }
}

#[derive(Debug)]
pub(super) struct Allocation {
    id: EnvironmentId,
    root: std::path::PathBuf,
}

impl Allocation {
    pub(super) fn new(id: EnvironmentId, root: &std::path::Path) -> Self {
        Self {
            id,
            root: root.to_owned(),
        }
    }

    fn path(&self) -> std::path::PathBuf {
        kr_ipc::paths::allocation_path(&self.root, self.id)
    }

    fn matches(&self, state: &str) -> bool {
        let matches = |path: &std::path::Path, expected: String| {
            matches!(kr_ipc::paths::read_owner_only_file(path, 128),
                Ok(Some(bytes)) if bytes == expected.as_bytes())
        };
        matches(&self.root.join("environment-id"), format!("{}\n", self.id))
            && matches(&self.path(), format!("1 {} {state}\n", self.id))
    }

    fn current(&self, tx: &Transaction<'_>) -> rusqlite::Result<bool> {
        let nonce = tx.query_row(
            "SELECT value FROM settings WHERE name='setup:checkpoint' AND typeof(value)='text' AND length(value)=36",
            [], |row|Ok(row.get_ref(0)?.as_str().unwrap_or_default().to_owned())).optional()?;
        Ok(nonce.is_some_and(|value| {
            value.parse::<kr_protocol::scalars::Uuid>().is_ok() && self.matches(&value)
        }))
    }

    fn publish(&self, tx: &Transaction<'_>) -> rusqlite::Result<()> {
        let nonce = kr_ipc::new_uuid();
        tx.execute(
            "INSERT INTO settings VALUES ('setup:checkpoint',?1)
            ON CONFLICT(name) DO UPDATE SET value=excluded.value",
            [nonce.to_string()],
        )?;
        kr_ipc::paths::write_owner_only_file(
            &self.path(),
            format!("1 {} {nonce}\n", self.id).as_bytes(),
        )
        .map_err(|error| rusqlite::Error::ToSqlConversionFailure(Box::new(error)))?;
        Ok(())
    }
}

// The database starts with a single pending claim. On restart the same pair can still
// enrol. A lost catalogue cannot claim again, even if its environment directory was lost.
pub(super) fn prepare(
    tx: &Transaction<'_>,
    allocation: Option<&Allocation>,
    fresh: bool,
) -> rusqlite::Result<()> {
    tx.execute_batch(
        "CREATE TEMP TABLE creation (revision INTEGER, environment TEXT);
        CREATE TEMP TABLE changed (id INTEGER); INSERT INTO changed VALUES(0);
        CREATE TEMP TRIGGER pending_delete AFTER DELETE ON main.settings
        WHEN OLD.name='setup:pending'
        BEGIN UPDATE changed SET id=1; END;
        CREATE TEMP TRIGGER decision_insert AFTER INSERT ON main.settings
        WHEN NEW.name GLOB 'setup:decision:*' OR NEW.name='setup:origin'
        BEGIN UPDATE changed SET id=1; END;
        CREATE TEMP TRIGGER decision_update AFTER UPDATE ON main.settings
        WHEN NEW.name GLOB 'setup:decision:*' OR NEW.name='setup:origin'
        BEGIN UPDATE changed SET id=1; END;",
    )?;
    let Some(allocation) = allocation else {
        return Ok(());
    };
    if fresh && allocation.matches("allocated") {
        for &(_, sql) in HISTORY {
            tx.execute_batch(sql)?;
        }
        tx.pragma_update(None, "user_version", SETUP_SCHEMA_VERSION)?;
        allocation.publish(tx)?;
        tx.execute(
            "INSERT INTO settings VALUES ('setup:pending',?1)",
            [allocation.id.to_string()],
        )?;
    }
    if allocation.current(tx)? {
        tx.execute(
            "INSERT INTO temp.creation SELECT data_version,?1 FROM pragma_data_version
            WHERE EXISTS(SELECT 1 FROM settings WHERE name='setup:pending' AND value=?1)",
            [allocation.id.to_string()],
        )?;
    }
    Ok(())
}

// Advance under SQLite's write lock, before commit. An interrupted commit leaves a
// mismatch. Neither side may repair the other from an older snapshot.
pub(super) fn advance(
    tx: &Transaction<'_>,
    allocation: Option<&Allocation>,
) -> rusqlite::Result<()> {
    if tx.execute("UPDATE temp.changed SET id=0 WHERE id=1", [])? != 0
        && let Some(allocation) = allocation
        && allocation.current(tx)?
    {
        allocation.publish(tx)?;
    }
    Ok(())
}
