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
    if downgraded && !has_setup_state(tx)? {
        return Ok(false);
    }
    // Check again on every write. Another connection can upgrade an open store.
    let allocation = allocation.ok_or(rusqlite::Error::InvalidQuery)?;
    if downgraded {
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
    if retired != 0 {
        allocation.retire(tx)?;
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

enum RemovalHistory {
    Contradictory,
    Empty,
    Recorded,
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
             AND NOT EXISTS(SELECT 1 FROM settings WHERE name='removed:' || ?2 OR name='tester_left:' || ?2 OR name='tester_origin:' || ?2)",
             [environment.to_string(),key.to_string()],|row| row.get(0)).map_err(|source| self.failure(&source))
    }

    fn has_scoped_decision(
        &self,
        environment: EnvironmentId,
        plugin: &PluginId,
    ) -> CatalogueResult<bool> {
        self.has_setting(&crate::seed::scoped_decision(environment, plugin))
    }

    fn candidate(
        &self,
        environment: EnvironmentId,
        key: &EnrolmentKey,
        package: &BundledPackage,
    ) -> CatalogueResult<bool> {
        let plugin = &package.plugin_id;
        if self.has_seed_decision(environment, plugin)?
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

    pub(crate) fn seeded_key(&self, key: &EnrolmentKey) -> CatalogueResult<bool> {
        self.transaction.query_row(
            "SELECT EXISTS(SELECT 1 FROM settings WHERE name='setup:key' AND value=?1)
             AND EXISTS(SELECT 1 FROM settings WHERE name='setup:lineage' AND value IN ('1','tester'))",
            [key.as_str()], |row| row.get(0),
        ).map_err(|source| self.failure(&source))
    }

    // A removal record can rule out owner origin even if its value is unreadable.
    // Only removed_tester_repository can establish a deliberate tester removal.
    pub(crate) fn has_seed_removal(&self, key: &EnrolmentKey) -> CatalogueResult<bool> {
        self.has_setting(&format!("{}{key}", crate::seed::REMOVED))
    }

    pub(crate) fn removed_seed_keys(&self) -> CatalogueResult<Vec<EnrolmentKey>> {
        let failed = |source| self.failure(&source);
        let mut query = self
            .transaction
            .prepare("SELECT name FROM settings WHERE name GLOB 'removed:*'")
            .map_err(failed)?;
        let mut rows = query.query([]).map_err(failed)?;
        let mut keys = Vec::new();
        while let Some(row) = rows.next().map_err(failed)? {
            if let Ok(name) = row.get_ref(0).map_err(failed)?.as_str()
                && let Some(text) = name.strip_prefix(crate::seed::REMOVED)
                && let Ok(key) = EnrolmentKey::parse(text)
            {
                keys.push(key);
            }
        }
        Ok(keys)
    }

    // Missing or damaged evidence keeps the warning. This read can only explain a refusal.
    pub(crate) fn removed_tester_repository(
        &self,
        key: &EnrolmentKey,
        environment: EnvironmentId,
    ) -> bool {
        self.proves_removal(key, environment).unwrap_or(false)
    }

    fn proves_removal(
        &self,
        key: &EnrolmentKey,
        environment: EnvironmentId,
    ) -> CatalogueResult<bool> {
        let version = self.format()?;
        if !(super::MARKED_SCHEMA_VERSION..=SCHEMA_VERSION).contains(&version) {
            return Ok(false);
        }
        let consistent: bool = self.transaction.query_row(
            "SELECT EXISTS(SELECT 1 FROM settings WHERE name='seeded:' || ?1 AND value='tester')
             AND EXISTS(SELECT 1 FROM settings WHERE name='removed:' || ?1 AND value='1')
             AND EXISTS(SELECT 1 FROM settings WHERE name='tester_origin:' || ?1 AND value='1')
             AND NOT EXISTS(SELECT 1 FROM enrolments WHERE enrolment_key=?1)
             AND NOT EXISTS(SELECT 1 FROM settings WHERE name='tester_left:' || ?1
                 OR name GLOB 'seed_provenance:*' OR name='setup:pending'
                 OR (name GLOB 'seeded:*' AND name <> 'seeded:' || ?1)
                 OR (name GLOB 'removed:*' AND name <> 'removed:' || ?1))",
            [key.as_str()], |row| row.get(0),
        ).map_err(|source| self.failure(&source))?;
        if !consistent {
            return Ok(false);
        }
        if version < SETUP_SCHEMA_VERSION {
            return Ok(!has_setup_state(self.transaction).map_err(|source| self.failure(&source))?);
        }
        if !self.allocation.is_some_and(|a| a.id == environment)
            || !intact(self.transaction).map_err(|source| self.failure(&source))?
            || self.setting("setup:origin")?.as_deref() != Some("retired")
        {
            return Ok(false);
        }
        let Some(original) = self.tester_lineage()? else {
            return Ok(false);
        };
        let has_rows = match self.removal_history(environment, &original)? {
            RemovalHistory::Contradictory => return Ok(false),
            RemovalHistory::Empty => false,
            RemovalHistory::Recorded => true,
        };
        if original == *key {
            return Ok(true);
        }
        // A root change leaves the original key in history. While any release
        // still refers to it the catalogue also keeps its old-origin marker.
        let enrolled: bool = self
            .transaction
            .query_row(
                "SELECT EXISTS(SELECT 1 FROM enrolments WHERE enrolment_key=?1)",
                [original.as_str()],
                |row| row.get(0),
            )
            .map_err(|source| self.failure(&source))?;
        if enrolled {
            return Ok(false);
        }
        let marker = self.setting(&format!("{}{original}", crate::seed::LEFT_TESTER))?;
        let origin = self.setting(&format!("{}{original}", crate::seed::TESTER_ORIGIN))?;
        if self.holds_key(original.as_str())? {
            return Ok(marker.as_deref() == Some("1") && origin.as_deref() == Some("1"));
        }
        Ok(marker.is_none() && origin.is_none() && has_rows)
    }

    // Only matching rows can corroborate a former key.
    fn removal_history(
        &self,
        environment: EnvironmentId,
        original: &EnrolmentKey,
    ) -> CatalogueResult<RemovalHistory> {
        let mut decisions = std::collections::BTreeMap::new();
        let prefix = format!("setup:decision:{environment}:");
        for (name, value) in self.settings_with_prefix("setup:")? {
            match name.as_str() {
                "setup:key" | "setup:lineage" | "setup:origin" => continue,
                "setup:checkpoint"
                    if value
                        .parse::<kr_protocol::scalars::Uuid>()
                        .is_ok_and(|id| id.to_string() == value) =>
                {
                    continue;
                }
                _ => {}
            }
            let Some(plugin) = name.strip_prefix(&prefix) else {
                return Ok(RemovalHistory::Contradictory);
            };
            if !plugin.split_once('/').is_some_and(|(publisher, package)| {
                kr_plugin_sdk::ids::PublisherId::new(publisher).is_ok()
                    && kr_plugin_sdk::ids::PluginName::new(package).is_ok()
            }) {
                return Ok(RemovalHistory::Contradictory);
            };
            decisions.insert(plugin.to_owned(), value);
        }
        let failed = |source| self.failure(&source);
        let mut query = self
            .transaction
            .prepare(
                "SELECT h.environment_id, h.plugin_id, h.enrolment_key, h.package_digest, h.seeded,
                        CASE WHEN h.seeded=0 THEN i.plugin_id IS NULL
                             WHEN i.enrolment_key=h.enrolment_key AND i.package_digest=h.package_digest
                              AND i.repository_id='official' AND i.enabled=1 AND i.pinned=0
                              AND i.granted='[]' THEN 1 ELSE 0 END
                 FROM main.setup_history AS h
                 LEFT JOIN main.installations AS i USING (environment_id, plugin_id)",
            )
            .map_err(failed)?;
        let mut rows = query.query([]).map_err(failed)?;
        let mut history = RemovalHistory::Empty;
        let environment = environment.to_string();
        while let Some(row) = rows.next().map_err(failed)? {
            let text = |index: usize| row.get::<_, String>(index).map_err(failed);
            let plugin = text(1)?;
            let digest = text(3)?;
            let seeded = row.get::<_, i64>(4).map_err(failed)?;
            if text(0)? != environment
                || text(2)? != original.as_str()
                || !matches!(seeded, 0 | 1)
                || PayloadDigest::parse(&digest).is_err()
            {
                return Ok(RemovalHistory::Contradictory);
            }
            let Some(value) = decisions.remove(&plugin) else {
                return Ok(RemovalHistory::Contradictory);
            };
            // The installation triggers record every change. An unchanged
            // decision must still describe the installation under the original key.
            if value != "changed"
                && (value != format!("{seeded}:{digest}")
                    || !row.get::<_, bool>(5).map_err(failed)?)
            {
                return Ok(RemovalHistory::Contradictory);
            }
            history = RemovalHistory::Recorded;
        }
        // Owner changes can concern packages the seed never tracked.
        if decisions.values().any(|value| value != "changed") {
            return Ok(RemovalHistory::Contradictory);
        }
        Ok(history)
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
        if !self.tracking(environment, key)? || self.has_scoped_decision(environment, plugin)? {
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
            AND NOT EXISTS(SELECT 1 FROM settings WHERE name GLOB 'seeded:*' OR name GLOB 'removed:*'
                OR name GLOB 'seed_installed:*' OR name GLOB 'tester_left:*' OR name GLOB 'tester_origin:*'
                OR (name GLOB 'setup:*' AND name NOT IN ('setup:pending','setup:checkpoint')))",
            [environment.to_string()], |row| row.get(0),
        ).map_err(|source| self.failure(&source))?;
        Ok(witnessed
            && self.only_refused_receipts()?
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

    // A failed publication must undo the grant, revision and receipt but leave the
    // retirement in the outer transaction under the same lock.
    pub(crate) fn install_setup(&self, installation: &Installation) -> CatalogueResult<()> {
        self.execute("SAVEPOINT setup_action", [])?;
        self.execute("UPDATE temp.changed SET required=1", [])?;
        self.install(installation)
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

    fn witness(&self) -> kr_ipc::Result<Option<String>> {
        use kr_ipc::paths::read_owner_only_file;
        let identity = read_owner_only_file(&self.root.join("environment-id"), 128)?;
        if identity.as_deref() != Some(format!("{}\n", self.id).as_bytes()) {
            return Ok(None);
        }
        let bytes = read_owner_only_file(&self.path(), 128)?;
        let state = bytes
            .as_deref()
            .and_then(|bytes| std::str::from_utf8(bytes).ok())
            .and_then(|text| text.strip_prefix(&format!("1 {} ", self.id)))
            .and_then(|state| state.strip_suffix('\n'))
            .filter(|state| {
                *state == "allocated"
                    || state
                        .parse::<kr_protocol::scalars::Uuid>()
                        .is_ok_and(|id| id.to_string() == *state)
            });
        Ok(state.map(str::to_owned))
    }

    fn matches(&self, expected: &str) -> bool {
        match self.witness() {
            Ok(state) => state.as_deref() == Some(expected),
            Err(error) => {
                diagnostic(format_args!("cannot read the environment witness: {error}"));
                false
            }
        }
    }

    fn current(&self, tx: &Transaction<'_>) -> rusqlite::Result<bool> {
        let nonce = tx.query_row(
            "SELECT value FROM settings WHERE name='setup:checkpoint' AND typeof(value)='text' AND length(value)=36",
            [], |row|Ok(row.get_ref(0)?.as_str().unwrap_or_default().to_owned())).optional()?;
        Ok(nonce.is_some_and(|value| self.matches(&value)))
    }

    fn publish(&self, tx: &Transaction<'_>) -> rusqlite::Result<bool> {
        let nonce = kr_ipc::new_uuid();
        if let Err(error) = kr_ipc::paths::write_owner_only_file(
            &self.path(),
            format!("1 {} {nonce}\n", self.id).as_bytes(),
        ) {
            // The rename may have succeeded before the directory flush failed.
            diagnostic(format_args!(
                "cannot confirm checkpoint publication: {error}"
            ));
            return Ok(false);
        }
        tx.execute(
            "INSERT INTO settings VALUES ('setup:checkpoint',?1)
            ON CONFLICT(name) DO UPDATE SET value=excluded.value",
            [nonce.to_string()],
        )?;
        Ok(true)
    }

    // Under the controller singleton, remove only a recognised owner-only witness
    // for the published identity. Retry the read even if the first read failed.
    fn invalidate(&self) {
        match self.witness() {
            Ok(Some(_)) => {
                if let Err(error) = std::fs::remove_file(self.path())
                    .and_then(|()| kr_flush::flush_directory(&self.root, kr_flush::NameKind::File))
                {
                    diagnostic(format_args!("cannot confirm witness retirement: {error}"));
                }
            }
            Ok(None) => {}
            Err(error) => diagnostic(format_args!(
                "cannot verify the witness for retirement: {error}"
            )),
        }
    }

    fn retire(&self, tx: &Transaction<'_>) -> rusqlite::Result<()> {
        if tx.execute("DELETE FROM settings WHERE name='setup:checkpoint'", [])? != 0 {
            diagnostic(format_args!(
                "checkpoint missing, inconsistent or interrupted; automatic setup retired"
            ));
        }
        self.invalidate();
        Ok(())
    }
}

fn diagnostic(reason: std::fmt::Arguments<'_>) {
    use std::io::Write;
    let _ = writeln!(std::io::stderr().lock(), "catalogue setup: {reason}");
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
        CREATE TEMP TABLE changed (id INTEGER, required INTEGER); INSERT INTO changed VALUES(0,0);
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
        if !allocation.publish(tx)? {
            allocation.invalidate();
            return Ok(());
        }
        for &(_, sql) in HISTORY {
            tx.execute_batch(sql)?;
        }
        tx.pragma_update(None, "user_version", SETUP_SCHEMA_VERSION)?;
        tx.execute(
            "INSERT INTO settings VALUES ('setup:pending',?1)",
            [allocation.id.to_string()],
        )?;
    }
    if !allocation.current(tx)? {
        // This includes an allocation left by an earlier writer on an existing store.
        allocation.retire(tx)?;
    } else {
        tx.execute(
            "INSERT INTO temp.creation SELECT data_version,?1 FROM pragma_data_version
            WHERE EXISTS(SELECT 1 FROM settings WHERE name='setup:pending' AND value=?1)",
            [allocation.id.to_string()],
        )?;
    }
    Ok(())
}

pub(super) enum Publication {
    Ordinary,
    Setup,
    Retired,
}

// A definite refusal must preserve only the rotation we just published. Never
// infer a usable checkpoint from a file or replace a missing setting.
pub(super) fn abandon_setup(
    tx: &Transaction<'_>,
    allocation: Option<&Allocation>,
) -> rusqlite::Result<()> {
    let allocation = allocation.ok_or(rusqlite::Error::InvalidQuery)?;
    let nonce: String = tx.query_row(
        "SELECT value FROM settings WHERE name='setup:checkpoint'",
        [],
        |row| row.get(0),
    )?;
    tx.execute_batch("ROLLBACK TO setup_action")?;
    if !allocation.matches(&nonce) {
        return allocation.retire(tx);
    }
    if tx.execute(
        "UPDATE settings SET value=?1 WHERE name='setup:checkpoint'",
        [nonce],
    )? != 1
    {
        return Err(rusqlite::Error::InvalidQuery);
    }
    Ok(())
}

// Advance under SQLite's write lock, before commit. An interrupted commit leaves a
// mismatch. Neither side may repair the other from an older snapshot.
pub(super) fn advance(
    tx: &Transaction<'_>,
    allocation: Option<&Allocation>,
) -> rusqlite::Result<Publication> {
    let required: bool = tx.query_row("SELECT required FROM temp.changed", [], |row| row.get(0))?;
    if tx.execute("UPDATE temp.changed SET id=0 WHERE id=1", [])? != 0 || required {
        let allocation = allocation.ok_or(rusqlite::Error::InvalidQuery)?;
        if !allocation.current(tx)? || !allocation.publish(tx)? {
            if required {
                tx.execute_batch("ROLLBACK TO setup_action")?;
            }
            allocation.retire(tx)?;
            return Ok(if required {
                Publication::Retired
            } else {
                Publication::Ordinary
            });
        }
        if required {
            tx.execute("UPDATE temp.changed SET required=0", [])?;
            return Ok(Publication::Setup);
        }
    }
    Ok(Publication::Ordinary)
}
