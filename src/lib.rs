use fs2::FileExt;
use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::fs::OpenOptions;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::time::SystemTime;

/// Normalize a MAC address to uppercase with no delimiters.
pub fn normalize_mac(mac: &str) -> String {
    mac.chars()
        .filter(|c| !matches!(c, ':' | '-' | '.'))
        .collect::<String>()
        .to_uppercase()
}

#[derive(Clone, Debug)]
pub struct DeviceMetadata {
    pub vendor: String,
    pub flavor: String,
    pub mac_addresses: Vec<String>,
    pub radio_mac_addresses: Vec<String>,
    pub sku: String,
    pub serial_number: String,
    pub platform: Option<String>,
    pub modules: Vec<ModuleRecord>,
}

#[derive(Serialize, Deserialize, Clone, Debug, PartialEq)]
pub struct AssetRecord {
    pub asset_tag: String,
    pub vendor: String,
    pub flavor: String,
    pub mac_addresses: Vec<String>,
    pub radio_mac_addresses: Vec<String>,
    pub sku: String,
    pub serial_number: String,
    pub platform: Option<String>,
    pub owner: String,
    pub registered_at: String,
    pub modules: Vec<ModuleRecord>,
}

#[derive(Serialize, Deserialize, Clone, Debug, PartialEq)]
pub struct ModuleRecord {
    pub sku: String,
    pub serial_number: String,
    pub mac_address: Option<String>,
}

struct AssetCacheInner {
    records: Vec<AssetRecord>,
    by_asset_tag: HashMap<String, Vec<usize>>,
    by_mac: HashMap<String, Vec<usize>>,
    by_serial: HashMap<String, Vec<usize>>,
    by_radio_mac: HashMap<String, Vec<usize>>,
    last_mtime: Option<SystemTime>,
    force_reload: bool,
}

impl AssetCacheInner {
    fn empty() -> Self {
        AssetCacheInner {
            records: Vec::new(),
            by_asset_tag: HashMap::new(),
            by_mac: HashMap::new(),
            by_serial: HashMap::new(),
            by_radio_mac: HashMap::new(),
            last_mtime: None,
            force_reload: false,
        }
    }

    fn build_indexes(&mut self) {
        self.by_asset_tag.clear();
        self.by_mac.clear();
        self.by_serial.clear();
        self.by_radio_mac.clear();

        for (idx, record) in self.records.iter().enumerate() {
            self.by_asset_tag
                .entry(record.asset_tag.clone())
                .or_default()
                .push(idx);

            self.by_serial
                .entry(record.serial_number.clone())
                .or_default()
                .push(idx);

            for mac in &record.mac_addresses {
                self.by_mac
                    .entry(normalize_mac(mac))
                    .or_default()
                    .push(idx);
            }

            for mac in &record.radio_mac_addresses {
                self.by_radio_mac
                    .entry(normalize_mac(mac))
                    .or_default()
                    .push(idx);
            }
        }
    }
}

pub struct AssetCache {
    inner: std::sync::RwLock<AssetCacheInner>,
    inventory_path: PathBuf,
}

fn load_from_path(path: &std::path::Path) -> (Vec<AssetRecord>, Option<SystemTime>) {
    match std::fs::metadata(path) {
        Err(_) => (Vec::new(), None),
        Ok(meta) => {
            let mtime = meta.modified().ok();
            match std::fs::read_to_string(path) {
                Err(_) => (Vec::new(), mtime),
                Ok(contents) => {
                    let mut records = Vec::new();
                    for (lineno, line) in contents.lines().enumerate() {
                        let line = line.trim();
                        if line.is_empty() {
                            continue;
                        }
                        match serde_json::from_str::<AssetRecord>(line) {
                            Ok(record) => records.push(record),
                            Err(e) => {
                                eprintln!(
                                    "ayciam: skipping malformed JSONL line {}: {}",
                                    lineno + 1,
                                    e
                                );
                            }
                        }
                    }
                    (records, mtime)
                }
            }
        }
    }
}

fn reload_inner(inner: &mut AssetCacheInner, path: &std::path::Path) {
    let (records, mtime) = load_from_path(path);
    inner.records = records;
    inner.last_mtime = mtime;
    inner.force_reload = false;
    inner.build_indexes();
}

impl AssetCache {
    pub fn new(inventory_path: PathBuf) -> anyhow::Result<Self> {
        let mut inner = AssetCacheInner::empty();
        reload_inner(&mut inner, &inventory_path);
        Ok(AssetCache {
            inner: std::sync::RwLock::new(inner),
            inventory_path,
        })
    }

    pub fn invalidate(&self) {
        let mut inner = self.inner.write().unwrap();
        inner.force_reload = true;
    }

    fn check_reload(&self) {
        // First check with a read lock whether reload is needed.
        let needs_reload = {
            let inner = self.inner.read().unwrap();
            if inner.force_reload {
                true
            } else {
                match std::fs::metadata(&self.inventory_path) {
                    Err(_) => false,
                    Ok(meta) => match meta.modified() {
                        Err(_) => false,
                        Ok(file_mtime) => match inner.last_mtime {
                            None => true,
                            Some(recorded) => {
                                file_mtime
                                    .duration_since(recorded)
                                    .map(|d| d.as_secs() >= 1)
                                    .unwrap_or(false)
                            }
                        },
                    },
                }
            }
        };

        if needs_reload {
            let mut inner = self.inner.write().unwrap();
            // Re-check under write lock to avoid TOCTOU.
            let still_needs = if inner.force_reload {
                true
            } else {
                match std::fs::metadata(&self.inventory_path) {
                    Err(_) => false,
                    Ok(meta) => match meta.modified() {
                        Err(_) => false,
                        Ok(file_mtime) => match inner.last_mtime {
                            None => true,
                            Some(recorded) => file_mtime
                                .duration_since(recorded)
                                .map(|d| d.as_secs() >= 1)
                                .unwrap_or(false),
                        },
                    },
                }
            };
            if still_needs {
                reload_inner(&mut inner, &self.inventory_path);
            }
        }
    }

    pub fn lookup_by_asset_tag(&self, tag: &str) -> Vec<AssetRecord> {
        self.check_reload();
        let inner = self.inner.read().unwrap();
        inner
            .by_asset_tag
            .get(tag)
            .map(|indices| {
                indices
                    .iter()
                    .filter_map(|&i| inner.records.get(i).cloned())
                    .collect()
            })
            .unwrap_or_default()
    }

    pub fn lookup_by_mac(&self, mac: &str) -> Vec<AssetRecord> {
        self.check_reload();
        let normalized = normalize_mac(mac);
        let inner = self.inner.read().unwrap();
        inner
            .by_mac
            .get(&normalized)
            .map(|indices| {
                indices
                    .iter()
                    .filter_map(|&i| inner.records.get(i).cloned())
                    .collect()
            })
            .unwrap_or_default()
    }

    pub fn lookup_by_serial(&self, serial: &str) -> Vec<AssetRecord> {
        self.check_reload();
        let inner = self.inner.read().unwrap();
        inner
            .by_serial
            .get(serial)
            .map(|indices| {
                indices
                    .iter()
                    .filter_map(|&i| inner.records.get(i).cloned())
                    .collect()
            })
            .unwrap_or_default()
    }

    pub fn lookup_by_radio_mac(&self, mac: &str) -> Vec<AssetRecord> {
        self.check_reload();
        let normalized = normalize_mac(mac);
        let inner = self.inner.read().unwrap();
        inner
            .by_radio_mac
            .get(&normalized)
            .map(|indices| {
                indices
                    .iter()
                    .filter_map(|&i| inner.records.get(i).cloned())
                    .collect()
            })
            .unwrap_or_default()
    }
}

/// Add a serial number to the whitelist file if not already present.
/// Reads the file first to check for duplicates, then appends via O_APPEND if needed.
/// No flock needed — for serials that ayciam appends, ayciam is the sole appender.
/// TOCTOU race with concurrent non-ayciam writers is accepted — duplicate
/// lines are tolerable (consumers parse into a set).
/// Sync — no flock wait, just a quick file read + conditional append.
pub fn register_serial(serial_file: &Path, serial: &str) -> anyhow::Result<()> {
    // Check if already present, handling missing file gracefully.
    if let Ok(contents) = std::fs::read_to_string(serial_file) {
        let already_present = contents.lines().any(|line| {
            let trimmed = line.trim();
            // Skip comments and blank lines; compare bare serials.
            !trimmed.is_empty() && !trimmed.starts_with('#') && trimmed == serial
        });
        if already_present {
            return Ok(());
        }
    }

    // Append (or create) the serial on its own line using O_APPEND.
    let mut file = OpenOptions::new()
        .create(true)
        .append(true)
        .open(serial_file)?;
    writeln!(file, "{}", serial)?;
    Ok(())
}

/// Seed the whitelist file with all serial numbers from the inventory.
/// Called at startup if the whitelist file does not exist.
/// Malformed JSONL lines are skipped with a warning.
pub fn seed_whitelist(inventory_path: &Path, serial_file: &Path) -> anyhow::Result<()> {
    let serials: Vec<String> = match std::fs::read_to_string(inventory_path) {
        Err(_) => {
            // Inventory doesn't exist; produce an empty whitelist.
            Vec::new()
        }
        Ok(contents) => {
            let mut serials = Vec::new();
            for (lineno, line) in contents.lines().enumerate() {
                let line = line.trim();
                if line.is_empty() {
                    continue;
                }
                match serde_json::from_str::<AssetRecord>(line) {
                    Ok(record) => serials.push(record.serial_number),
                    Err(e) => {
                        eprintln!(
                            "ayciam: seed_whitelist: skipping malformed JSONL line {}: {}",
                            lineno + 1,
                            e
                        );
                    }
                }
            }
            serials
        }
    };

    let mut file = std::fs::File::create(serial_file)?;
    for serial in &serials {
        writeln!(file, "{}", serial)?;
    }
    Ok(())
}

/// Parse the base ethernet MAC address from `show version` output.
/// Looks for the line "Base ethernet MAC Address       : XX:XX:XX:XX:XX:XX"
/// Returns the MAC normalized (uppercase, no delimiters), or None if not found.
pub fn parse_base_mac(show_version_output: &str) -> Option<String> {
    for line in show_version_output.lines() {
        let lower = line.to_lowercase();
        if lower.contains("base ethernet mac address") {
            if let Some(colon_pos) = line.find(':') {
                // Find the last ':' that separates key from value (not inside the MAC itself).
                // The key contains no ':', so the first ':' splits key from value.
                let after = line[colon_pos + 1..].trim();
                // Verify it looks like a MAC (has colons or dashes and right length).
                if !after.is_empty() {
                    return Some(normalize_mac(after));
                }
            }
        }
    }
    None
}

/// A row from the show version switch table.
#[derive(Clone, Debug, PartialEq)]
pub struct SwitchTableEntry {
    pub switch_number: u32,
    pub ports: u32,
    pub model: String,
    pub serial: String,
    pub mac_address: String, // Normalized
    pub hw_ver: String,
    pub sw_ver: String,
}

/// Parse the switch table from `show version` output.
/// The table appears after a header line like:
/// "Switch  Ports    Model                Serial No.   MAC address     Hw Ver.       Sw Ver."
/// followed by a dashes separator line, then data rows.
/// Returns empty Vec if no table found or table has only one row (standalone).
pub fn parse_switch_table(show_version_output: &str) -> Vec<SwitchTableEntry> {
    let lines: Vec<&str> = show_version_output.lines().collect();

    // Find the header line.
    let header_idx = lines.iter().position(|line| {
        let l = line.to_lowercase();
        l.contains("switch") && l.contains("ports") && l.contains("model") && l.contains("serial") && l.contains("mac")
    });

    let header_idx = match header_idx {
        Some(idx) => idx,
        None => return Vec::new(),
    };

    // Skip the dashes separator line (header_idx + 1), data starts at header_idx + 2.
    let data_start = header_idx + 2;
    if data_start >= lines.len() {
        return Vec::new();
    }

    let mut entries = Vec::new();
    for line in &lines[data_start..] {
        let line = line.trim();
        if line.is_empty() {
            break;
        }
        // Strip leading '*' (active switch marker) and whitespace.
        let line = line.trim_start_matches('*').trim();

        // Split into whitespace-separated tokens.
        let tokens: Vec<&str> = line.split_whitespace().collect();
        // Expected: switch_number ports model serial mac hw_ver sw_ver  (7 tokens minimum)
        if tokens.len() < 7 {
            continue;
        }

        let switch_number = match tokens[0].parse::<u32>() {
            Ok(n) => n,
            Err(_) => continue,
        };
        let ports = match tokens[1].parse::<u32>() {
            Ok(n) => n,
            Err(_) => continue,
        };
        let model = tokens[2].to_string();
        let serial = tokens[3].to_string();
        let mac_address = normalize_mac(tokens[4]);
        let hw_ver = tokens[5].to_string();
        let sw_ver = tokens[6].to_string();

        entries.push(SwitchTableEntry {
            switch_number,
            ports,
            model,
            serial,
            mac_address,
            hw_ver,
            sw_ver,
        });
    }

    // Standalone device (single row) → return empty Vec.
    if entries.len() <= 1 {
        return Vec::new();
    }

    entries
}

/// Inner synchronous function that does all the flock + JSONL work for
/// `ensure_registered`. Runs inside `spawn_blocking`.
fn ensure_registered_inner(
    inventory_path: &Path,
    metadata: &DeviceMetadata,
    owner: &str,
) -> anyhow::Result<AssetRecord> {
    use std::io::{Read, Seek, SeekFrom};

    // Open (or create) the inventory file so we can flock on the fd.
    let mut file = OpenOptions::new()
        .read(true)
        .write(true)
        .append(true)
        .create(true)
        .open(inventory_path)?;

    // Acquire exclusive advisory flock with a 10-second polling timeout.
    let timeout = std::time::Duration::from_secs(10);
    let poll_interval = std::time::Duration::from_millis(50);
    let deadline = std::time::Instant::now() + timeout;
    loop {
        match file.try_lock_exclusive() {
            Ok(()) => break,
            Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => {
                if std::time::Instant::now() >= deadline {
                    anyhow::bail!("ensure_registered: timed out waiting for flock on {:?}", inventory_path);
                }
                std::thread::sleep(poll_interval);
            }
            Err(e) => return Err(e.into()),
        }
    }

    // Read JSONL from the locked fd, skipping malformed lines with a warning.
    file.seek(SeekFrom::Start(0))?;
    let mut contents = String::new();
    file.read_to_string(&mut contents)?;
    let mut records: Vec<AssetRecord> = Vec::new();
    for (lineno, line) in contents.lines().enumerate() {
        let line = line.trim();
        if line.is_empty() {
            continue;
        }
        match serde_json::from_str::<AssetRecord>(line) {
            Ok(record) => records.push(record),
            Err(e) => {
                eprintln!(
                    "ayciam: ensure_registered: skipping malformed JSONL line {} ({:?}): {}",
                    lineno + 1,
                    line,
                    e
                );
            }
        }
    }

    // If serial already exists, return the existing record (idempotent).
    if let Some(existing) = records
        .iter()
        .find(|r| r.serial_number == metadata.serial_number)
        .cloned()
    {
        // flock released on drop
        return Ok(existing);
    }

    // Generate the next S-prefixed asset tag.
    let max_s: u64 = records
        .iter()
        .filter_map(|r| {
            r.asset_tag
                .strip_prefix('S')
                .filter(|rest| rest.chars().all(|c| c.is_ascii_digit()))
                .and_then(|rest| rest.parse::<u64>().ok())
        })
        .max()
        .unwrap_or(0);
    let next = max_s + 1;
    let asset_tag = if next < 10_000 {
        format!("S{:04}", next)
    } else {
        format!("S{}", next)
    };

    // Build new record.
    let registered_at = chrono::Utc::now().to_rfc3339_opts(chrono::SecondsFormat::Secs, true);
    let new_record = AssetRecord {
        asset_tag,
        vendor: metadata.vendor.clone(),
        flavor: metadata.flavor.clone(),
        mac_addresses: metadata.mac_addresses.clone(),
        radio_mac_addresses: metadata.radio_mac_addresses.clone(),
        sku: metadata.sku.clone(),
        serial_number: metadata.serial_number.clone(),
        platform: metadata.platform.clone(),
        owner: owner.to_string(),
        registered_at,
        modules: metadata.modules.clone(),
    };

    // Append via the locked fd (opened with .append(true)).
    let line = serde_json::to_string(&new_record)?;
    writeln!(file, "{}", line)?;

    // flock released on drop
    Ok(new_record)
}

/// Idempotent registration: under flock (with 10-second timeout), checks
/// if serial exists in inventory; if not, generates next Sxxxx tag and
/// appends the record. Returns the AssetRecord (existing or newly created).
/// Uses spawn_blocking internally to avoid blocking the async runtime
/// during the flock wait (up to 10s) and file I/O.
pub async fn ensure_registered(
    inventory_path: &Path,
    metadata: &DeviceMetadata,
    owner: &str,
) -> anyhow::Result<AssetRecord> {
    let path = inventory_path.to_owned();
    let meta = metadata.clone();
    let owner = owner.to_string();
    tokio::task::spawn_blocking(move || ensure_registered_inner(&path, &meta, &owner))
        .await
        .map_err(|e| anyhow::anyhow!("spawn_blocking panicked: {}", e))?
}

// ─── helpers ─────────────────────────────────────────────────────────────────

/// Extract the switch number from an inventory item name.
/// Handles names like "Switch 1", "Switch 1 - Power Supply A", etc.
/// Returns the switch number (1-based) if found.
fn extract_switch_number_from_name(name: &str) -> Option<u32> {
    let lower = name.to_lowercase();
    let rest = lower.strip_prefix("switch ")?;
    // Take the number at the start of rest (may be followed by ' ', '-', etc.)
    let num_str = rest
        .split(|c: char| !c.is_ascii_digit())
        .next()?;
    num_str.parse::<u32>().ok()
}

// ─── fetch_unknown ────────────────────────────────────────────────────────────

/// Fetch the unknown devices list via ayurl.
/// Uses aycallhome::load_devices_ordered() internally, then collects
/// the values into a Vec (already deduplicated by serial via the IndexMap key).
pub async fn fetch_unknown(url: &str) -> anyhow::Result<Vec<aycallhome::Device>> {
    let devices = aycallhome::load_devices_ordered(url).await;
    Ok(devices.into_values().collect())
}

// ─── build_metadata ───────────────────────────────────────────────────────────

/// Build DeviceMetadata from show version and show inventory outputs.
/// This is the pure-logic core of discover_device, separated for testability.
pub fn build_metadata(
    show_version_output: &str,
    show_inventory_output: &str,
    expected_serial: &str,
) -> anyhow::Result<Vec<DeviceMetadata>> {
    // Parse show version
    let sv = aycfggen::show_parsers::parse_show_version(show_version_output)
        .ok_or_else(|| anyhow::anyhow!("failed to parse show version output"))?;

    // Parse switch table (multi-row = stack, empty = standalone)
    let switch_table = parse_switch_table(show_version_output);

    // Verify expected serial ("ANY" skips the check)
    if expected_serial != "ANY" {
        let serial_in_primary = sv.serial_number == expected_serial;
        let serial_in_table = switch_table.iter().any(|e| e.serial == expected_serial);
        if !serial_in_primary && !serial_in_table {
            anyhow::bail!(
                "serial {} not found: primary serial is {}, switch table has {} entries",
                expected_serial,
                sv.serial_number,
                switch_table.len()
            );
        }
    }

    // Parse inventory
    let inventory = aycfggen::show_parsers::parse_show_inventory(show_inventory_output);
    if inventory.is_empty() {
        anyhow::bail!(
            "show inventory yielded no parseable entries for device {} (raw output: {:?})",
            expected_serial,
            show_inventory_output
        );
    }

    if switch_table.is_empty() {
        // Standalone mode
        let base_mac = parse_base_mac(show_version_output).ok_or_else(|| {
            anyhow::anyhow!(
                "base MAC address not found in show version output for standalone device"
            )
        })?;

        // SKU from first inventory item (chassis), fallback to sv.platform
        let sku = inventory
            .first()
            .map(|item| item.pid.clone())
            .filter(|s| !s.is_empty())
            .unwrap_or_else(|| sv.platform.clone());

        // Platform from show version Model number (empty → None)
        let platform = if sv.platform.is_empty() {
            None
        } else {
            Some(sv.platform.clone())
        };

        // All remaining inventory items are modules
        let modules: Vec<ModuleRecord> = inventory
            .iter()
            .skip(1)
            .map(|item| ModuleRecord {
                sku: item.pid.clone(),
                serial_number: item.serial.clone(),
                mac_address: None,
            })
            .collect();

        Ok(vec![DeviceMetadata {
            vendor: "cisco".to_string(),
            flavor: "ios".to_string(),
            mac_addresses: vec![base_mac],
            radio_mac_addresses: vec![],
            sku,
            serial_number: sv.serial_number.clone(),
            platform,
            modules,
        }])
    } else {
        // Stack mode — per-member entries
        // Build a serial→inventory-item map for chassis lookups
        use std::collections::HashMap;
        let inv_by_serial: HashMap<&str, &aycfggen::show_parsers::InventoryItem> = inventory
            .iter()
            .map(|item| (item.serial.as_str(), item))
            .collect();

        // Identify which inventory items are chassis (matched to a member serial)
        let member_serials: std::collections::HashSet<&str> =
            switch_table.iter().map(|e| e.serial.as_str()).collect();

        let mut results: Vec<DeviceMetadata> = Vec::new();

        for entry in &switch_table {
            // Skip members with missing/empty MAC
            if entry.mac_address.is_empty() {
                eprintln!(
                    "ayciam: skipping stack member {} (no MAC address)",
                    entry.serial
                );
                continue;
            }

            // SKU: from matching inventory item, fallback to switch table model
            let sku = inv_by_serial
                .get(entry.serial.as_str())
                .map(|item| item.pid.clone())
                .filter(|s| !s.is_empty())
                .unwrap_or_else(|| entry.model.clone());

            // Platform: from switch table model (empty → None)
            let platform = if entry.model.is_empty() {
                None
            } else {
                Some(entry.model.clone())
            };

            // Modules: inventory items whose serial doesn't match any member serial,
            // assigned to the preceding member. We'll collect them after building members.
            results.push(DeviceMetadata {
                vendor: "cisco".to_string(),
                flavor: "ios".to_string(),
                mac_addresses: vec![entry.mac_address.clone()],
                radio_mac_addresses: vec![],
                sku,
                serial_number: entry.serial.clone(),
                platform,
                modules: vec![],
            });
        }

        if results.is_empty() {
            anyhow::bail!("all stack members were skipped (no MAC addresses found)");
        }

        // Assign module inventory items to the appropriate chassis member.
        // Strategy: for non-chassis items, try to determine which switch they belong to
        // by looking for "Switch N" prefix in the item name; fall back to the preceding
        // chassis item seen so far.
        // Default to first member so modules before any chassis item are assigned there
        let mut current_member_idx: Option<usize> = if results.is_empty() { None } else { Some(0) };
        for item in &inventory {
            if member_serials.contains(item.serial.as_str()) {
                // This is a chassis item; track its result index as the current member
                current_member_idx = results
                    .iter()
                    .position(|r| r.serial_number == item.serial);
            } else {
                // Non-chassis item (module/accessory) — determine target member:
                // 1. Try to parse "Switch N" from item name to find the right member
                // 2. Fall back to the last seen chassis member index
                let target_idx = extract_switch_number_from_name(&item.name)
                    .and_then(|switch_num| {
                        // switch_num is 1-based; find the result entry for that switch
                        switch_table
                            .iter()
                            .position(|e| e.switch_number == switch_num)
                            .and_then(|table_idx| {
                                // table_idx position in switch_table, but results may have
                                // fewer entries (skipped members); find by serial
                                let serial = &switch_table[table_idx].serial;
                                results.iter().position(|r| &r.serial_number == serial)
                            })
                    })
                    .or(current_member_idx);

                if let Some(idx) = target_idx {
                    results[idx].modules.push(ModuleRecord {
                        sku: item.pid.clone(),
                        serial_number: item.serial.clone(),
                        mac_address: None,
                    });
                }
            }
        }

        Ok(results)
    }
}

// ─── RunConfig + run() ───────────────────────────────────────────────────────

#[derive(Debug)]
pub struct RunConfig {
    pub unknown_url: String,
    pub inventory_path: PathBuf,
    pub serial_file: PathBuf,
    pub poll_interval: std::time::Duration,
    pub owner: String,
    pub username: String,
    pub password: String,
}

/// Main discovery loop. Runs until cancelled.
pub async fn run(config: RunConfig) -> anyhow::Result<()> {
    // Startup: create whitelist if it doesn't exist
    {
        // O_CREAT | O_EXCL via create_new
        match OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&config.serial_file)
        {
            Ok(_file) => {
                // File was just created — seed it
                seed_whitelist(&config.inventory_path, &config.serial_file)?;
            }
            Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => {
                // File exists — skip seeding
            }
            Err(e) => return Err(e.into()),
        }
    }

    // Create the asset cache
    let cache = AssetCache::new(config.inventory_path.clone())?;

    loop {
        // Poll unknown devices
        match fetch_unknown(&config.unknown_url).await {
            Ok(devices) => {
                for device in &devices {
                    // Try to discover the device
                    let members =
                        match discover_device(device, &config.username, &config.password).await {
                            Ok(m) => m,
                            Err(e) => {
                                eprintln!(
                                    "ayciam: failed to discover device {}: {}",
                                    device.serial, e
                                );
                                continue;
                            }
                        };

                    for metadata in &members {
                        // Check cache first
                        if !cache.lookup_by_serial(&metadata.serial_number).is_empty() {
                            // Already registered — skip to whitelist
                        } else {
                            // Register
                            match ensure_registered(
                                &config.inventory_path,
                                metadata,
                                &config.owner,
                            )
                            .await
                            {
                                Ok(_) => {
                                    cache.invalidate();
                                }
                                Err(e) => {
                                    eprintln!(
                                        "ayciam: failed to register {}: {}",
                                        metadata.serial_number, e
                                    );
                                    continue;
                                }
                            }
                        }

                        // Write serial to whitelist (fatal on error per spec)
                        register_serial(&config.serial_file, &metadata.serial_number)?;
                    }
                }
            }
            Err(e) => {
                eprintln!("ayciam: failed to fetch unknown devices: {}", e);
            }
        }

        tokio::time::sleep(config.poll_interval).await;
    }
}

// ─── run_single_device ───────────────────────────────────────────────────────

/// Run a single discovery round for one device, as if it appeared in the unknown list.
/// Creates a synthetic aycallhome::Device from the given serial and IP, then
/// discovers, registers, and whitelists it. Returns the AssetRecords created.
pub async fn run_single_device(
    serial: &str,
    ip: &str,
    inventory_path: &Path,
    serial_file: &Path,
    owner: &str,
    username: &str,
    password: &str,
) -> anyhow::Result<Vec<AssetRecord>> {
    let (last_ipv4, last_ipv6) = match ip.parse::<std::net::IpAddr>() {
        Ok(std::net::IpAddr::V4(_)) => (Some(ip.to_string()), None),
        Ok(std::net::IpAddr::V6(_)) => (None, Some(ip.to_string())),
        Err(_) => (Some(ip.to_string()), None),
    };

    let device = aycallhome::Device {
        serial: serial.to_string(),
        version: None,
        hostname: None,
        model: None,
        token: None,
        last_ipv4,
        last_ipv6,
        last_seen_ipv4: None,
        last_seen_ipv6: None,
        first_seen: None,
    };

    let members = discover_device(&device, username, password).await?;

    let mut records = Vec::new();
    for metadata in &members {
        let record = ensure_registered(inventory_path, metadata, owner).await?;
        register_serial(serial_file, &metadata.serial_number)?;
        records.push(record);
    }

    Ok(records)
}

// ─── discover_device ─────────────────────────────────────────────────────────

/// Connect to a device, run show version + show inventory, and return metadata.
pub async fn discover_device(
    device: &aycallhome::Device,
    username: &str,
    password: &str,
) -> anyhow::Result<Vec<DeviceMetadata>> {
    // Build connection attempts list (IPv6 preferred, then IPv4; SSH before Telnet)
    let mut attempts: Vec<(String, u16, ayclic::ConnectionType)> = Vec::new();
    if let Some(ref ipv6) = device.last_ipv6 {
        attempts.push((ipv6.clone(), 22, ayclic::ConnectionType::Ssh));
        attempts.push((ipv6.clone(), 23, ayclic::ConnectionType::Telnet));
    }
    if let Some(ref ipv4) = device.last_ipv4 {
        attempts.push((ipv4.clone(), 22, ayclic::ConnectionType::Ssh));
        attempts.push((ipv4.clone(), 23, ayclic::ConnectionType::Telnet));
    }

    if attempts.is_empty() {
        anyhow::bail!("no IP address available for device {}", device.serial);
    }

    let conn_timeout = std::time::Duration::from_secs(10);
    let cmd_timeout = std::time::Duration::from_secs(30);
    let mut conn = None;

    for (i, (ip, port, conntype)) in attempts.iter().enumerate() {
        let target = if ip.contains(':') {
            format!("[{}]:{}", ip, port)
        } else {
            format!("{}:{}", ip, port)
        };
        match tokio::time::timeout(
            conn_timeout,
            ayclic::CiscoIosConn::new(&target, conntype.clone(), username, password),
        )
        .await
        {
            Ok(Ok(c)) => {
                conn = Some(c);
                break;
            }
            Ok(Err(e)) => {
                eprintln!(
                    "ayciam: connection attempt {} to {} failed: {}",
                    i + 1,
                    target,
                    e
                );
                if i + 1 < attempts.len() {
                    tokio::time::sleep(std::time::Duration::from_secs(1)).await;
                }
            }
            Err(_) => {
                eprintln!(
                    "ayciam: connection attempt {} to {} timed out",
                    i + 1,
                    target
                );
                // On timeout, proceed immediately without sleeping
            }
        }
    }

    let mut conn = conn.ok_or_else(|| {
        anyhow::anyhow!("all connection attempts failed for device {}", device.serial)
    })?;

    // Run show version
    let show_version = tokio::time::timeout(cmd_timeout, conn.run_cmd("show version"))
        .await
        .map_err(|_| anyhow::anyhow!("show version timed out"))??;

    // Run show inventory
    let show_inventory = tokio::time::timeout(cmd_timeout, conn.run_cmd("show inventory"))
        .await
        .map_err(|_| anyhow::anyhow!("show inventory timed out"))??;

    let _ = conn.disconnect().await;

    build_metadata(&show_version, &show_inventory, &device.serial)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Write;
    use tempfile::TempDir;

    // ── normalize_mac tests (unchanged) ────────────────────────────────────

    #[test]
    fn test_colon_separated() {
        assert_eq!(normalize_mac("aa:bb:cc:dd:ee:ff"), "AABBCCDDEEFF");
    }

    #[test]
    fn test_dash_separated() {
        assert_eq!(normalize_mac("AA-BB-CC-DD-EE-FF"), "AABBCCDDEEFF");
    }

    #[test]
    fn test_dot_separated() {
        assert_eq!(normalize_mac("aabb.ccdd.eeff"), "AABBCCDDEEFF");
    }

    #[test]
    fn test_mixed_case() {
        assert_eq!(normalize_mac("Aa:Bb:Cc:Dd:Ee:Ff"), "AABBCCDDEEFF");
    }

    #[test]
    fn test_already_normalized() {
        assert_eq!(normalize_mac("AABBCCDDEEFF"), "AABBCCDDEEFF");
    }

    #[test]
    fn test_mixed_delimiters() {
        assert_eq!(normalize_mac("aa:bb-cc.dd:ee-ff"), "AABBCCDDEEFF");
    }

    #[test]
    fn test_empty_string() {
        assert_eq!(normalize_mac(""), "");
    }

    #[test]
    fn test_lowercase_no_delimiters() {
        assert_eq!(normalize_mac("aabbccddeeff"), "AABBCCDDEEFF");
    }

    // ── helpers ────────────────────────────────────────────────────────────

    fn sample_record(asset_tag: &str, serial: &str, mac: &str) -> AssetRecord {
        AssetRecord {
            asset_tag: asset_tag.to_string(),
            vendor: "cisco".to_string(),
            flavor: "ios".to_string(),
            mac_addresses: vec![mac.to_string()],
            radio_mac_addresses: vec![],
            sku: "C9300-48P".to_string(),
            serial_number: serial.to_string(),
            platform: Some("C9300-48P".to_string()),
            owner: "ops".to_string(),
            registered_at: "2024-01-01T00:00:00Z".to_string(),
            modules: vec![],
        }
    }

    fn write_records(path: &std::path::Path, records: &[AssetRecord]) {
        let mut f = std::fs::File::create(path).unwrap();
        for r in records {
            let line = serde_json::to_string(r).unwrap();
            writeln!(f, "{}", line).unwrap();
        }
    }

    // ── AssetCache tests ───────────────────────────────────────────────────

    // 1. new() with nonexistent file → empty cache, all lookups return empty
    #[test]
    fn test_new_nonexistent_file_empty_cache() {
        let dir = TempDir::new().unwrap();
        let path = dir.path().join("nonexistent.jsonl");
        let cache = AssetCache::new(path).unwrap();

        assert!(cache.lookup_by_asset_tag("ANY").is_empty());
        assert!(cache.lookup_by_mac("AA:BB:CC:DD:EE:FF").is_empty());
        assert!(cache.lookup_by_serial("SN001").is_empty());
        assert!(cache.lookup_by_radio_mac("AABBCCDDEEFF").is_empty());
    }

    // 2. new() with valid JSONL file → lookups work
    #[test]
    fn test_new_with_valid_jsonl() {
        let dir = TempDir::new().unwrap();
        let path = dir.path().join("inventory.jsonl");
        let rec = sample_record("ASSET-001", "SN001", "AA:BB:CC:DD:EE:01");
        write_records(&path, &[rec.clone()]);

        let cache = AssetCache::new(path).unwrap();
        let results = cache.lookup_by_asset_tag("ASSET-001");
        assert_eq!(results.len(), 1);
        assert_eq!(results[0], rec);
    }

    // 3. lookup_by_serial finds the right record
    #[test]
    fn test_lookup_by_serial() {
        let dir = TempDir::new().unwrap();
        let path = dir.path().join("inventory.jsonl");
        let rec1 = sample_record("ASSET-001", "SN001", "AA:BB:CC:DD:EE:01");
        let rec2 = sample_record("ASSET-002", "SN002", "AA:BB:CC:DD:EE:02");
        write_records(&path, &[rec1.clone(), rec2.clone()]);

        let cache = AssetCache::new(path).unwrap();
        let results = cache.lookup_by_serial("SN002");
        assert_eq!(results.len(), 1);
        assert_eq!(results[0], rec2);

        // Other serial should not appear
        assert!(cache.lookup_by_serial("SN999").is_empty());
    }

    // 4. lookup_by_mac normalizes input and finds records
    #[test]
    fn test_lookup_by_mac_normalizes_input() {
        let dir = TempDir::new().unwrap();
        let path = dir.path().join("inventory.jsonl");
        // Store MAC with colons
        let rec = sample_record("ASSET-001", "SN001", "aa:bb:cc:dd:ee:01");
        write_records(&path, &[rec.clone()]);

        let cache = AssetCache::new(path).unwrap();

        // Query with dashes
        let r1 = cache.lookup_by_mac("AA-BB-CC-DD-EE-01");
        assert_eq!(r1.len(), 1);
        assert_eq!(r1[0], rec);

        // Query already normalized
        let r2 = cache.lookup_by_mac("AABBCCDDEE01");
        assert_eq!(r2.len(), 1);

        // Query with dots
        let r3 = cache.lookup_by_mac("aabb.ccdd.ee01");
        assert_eq!(r3.len(), 1);

        // Wrong MAC returns nothing
        assert!(cache.lookup_by_mac("FF:FF:FF:FF:FF:FF").is_empty());
    }

    // 5. lookup_by_asset_tag works
    #[test]
    fn test_lookup_by_asset_tag() {
        let dir = TempDir::new().unwrap();
        let path = dir.path().join("inventory.jsonl");
        let rec = sample_record("ASSET-XYZ", "SN100", "AA:BB:CC:DD:EE:AA");
        write_records(&path, &[rec.clone()]);

        let cache = AssetCache::new(path).unwrap();
        let results = cache.lookup_by_asset_tag("ASSET-XYZ");
        assert_eq!(results.len(), 1);
        assert_eq!(results[0], rec);

        assert!(cache.lookup_by_asset_tag("ASSET-MISSING").is_empty());
    }

    // 6. lookup_by_radio_mac works (empty radio MACs returning nothing)
    #[test]
    fn test_lookup_by_radio_mac_empty() {
        let dir = TempDir::new().unwrap();
        let path = dir.path().join("inventory.jsonl");
        // sample_record has no radio MACs
        let rec = sample_record("ASSET-001", "SN001", "AA:BB:CC:DD:EE:01");
        write_records(&path, &[rec]);

        let cache = AssetCache::new(path).unwrap();
        assert!(cache.lookup_by_radio_mac("AA:BB:CC:DD:EE:01").is_empty());
        assert!(cache.lookup_by_radio_mac("AABBCCDDEEFF").is_empty());
    }

    #[test]
    fn test_lookup_by_radio_mac_with_data() {
        let dir = TempDir::new().unwrap();
        let path = dir.path().join("inventory.jsonl");
        let mut rec = sample_record("ASSET-001", "SN001", "AA:BB:CC:DD:EE:01");
        rec.radio_mac_addresses = vec!["11:22:33:44:55:66".to_string()];
        write_records(&path, &[rec.clone()]);

        let cache = AssetCache::new(path).unwrap();
        let results = cache.lookup_by_radio_mac("11-22-33-44-55-66");
        assert_eq!(results.len(), 1);
        assert_eq!(results[0], rec);
    }

    // 7. Malformed JSONL lines are skipped
    #[test]
    fn test_malformed_jsonl_lines_skipped() {
        let dir = TempDir::new().unwrap();
        let path = dir.path().join("inventory.jsonl");

        let rec = sample_record("ASSET-GOOD", "SN-GOOD", "AA:BB:CC:DD:EE:FF");
        let good_line = serde_json::to_string(&rec).unwrap();

        let mut f = std::fs::File::create(&path).unwrap();
        writeln!(f, "{}", good_line).unwrap();
        writeln!(f, "{{this is not valid json}}").unwrap();
        writeln!(f, r#"{{"missing":"fields"}}"#).unwrap();

        let cache = AssetCache::new(path).unwrap();
        // Only the good record should be loaded
        let results = cache.lookup_by_asset_tag("ASSET-GOOD");
        assert_eq!(results.len(), 1);
        assert_eq!(results[0], rec);
    }

    // 8. invalidate() forces reload on next lookup
    #[test]
    fn test_invalidate_forces_reload() {
        let dir = TempDir::new().unwrap();
        let path = dir.path().join("inventory.jsonl");

        let rec1 = sample_record("ASSET-001", "SN001", "AA:BB:CC:DD:EE:01");
        write_records(&path, &[rec1]);

        let cache = AssetCache::new(path.clone()).unwrap();
        assert_eq!(cache.lookup_by_asset_tag("ASSET-001").len(), 1);

        // Write a new record to the file (same mtime bucket — invalidate bypasses mtime)
        let rec2 = sample_record("ASSET-002", "SN002", "AA:BB:CC:DD:EE:02");
        write_records(&path, &[rec2.clone()]);

        // Without invalidate the cache might still serve stale data (mtime may not differ).
        // After invalidate(), next lookup must reload.
        cache.invalidate();

        let results = cache.lookup_by_asset_tag("ASSET-002");
        assert_eq!(results.len(), 1);
        assert_eq!(results[0], rec2);

        // Old record should no longer be present
        assert!(cache.lookup_by_asset_tag("ASSET-001").is_empty());
    }

    // 9. Empty file → empty cache
    #[test]
    fn test_empty_file() {
        let dir = TempDir::new().unwrap();
        let path = dir.path().join("inventory.jsonl");
        std::fs::write(&path, "").unwrap();
        let cache = AssetCache::new(path).unwrap();
        assert!(cache.lookup_by_serial("ANY").is_empty());
    }

    // 10. Whitespace-only lines are skipped
    #[test]
    fn test_whitespace_only_lines() {
        let dir = TempDir::new().unwrap();
        let path = dir.path().join("inventory.jsonl");
        let rec = sample_record("ASSET-001", "SN001", "AABBCCDDEEFF");
        let line = serde_json::to_string(&rec).unwrap();
        std::fs::write(&path, format!("\n  \n{}\n  \n", line)).unwrap();
        let cache = AssetCache::new(path).unwrap();
        assert_eq!(cache.lookup_by_serial("SN001").len(), 1);
    }

    // 11. Duplicate serials return multiple records
    #[test]
    fn test_duplicate_serial_returns_multiple() {
        let dir = TempDir::new().unwrap();
        let path = dir.path().join("inventory.jsonl");
        let rec1 = sample_record("ASSET-001", "SN-DUP", "AABBCCDDEE01");
        let rec2 = sample_record("ASSET-002", "SN-DUP", "AABBCCDDEE02");
        write_records(&path, &[rec1, rec2]);
        let cache = AssetCache::new(path).unwrap();
        assert_eq!(cache.lookup_by_serial("SN-DUP").len(), 2);
    }

    // 12. Mtime-based reload: write file, create cache, wait (fake via touch), verify new record
    #[test]
    fn test_mtime_based_reload() {
        let dir = TempDir::new().unwrap();
        let path = dir.path().join("inventory.jsonl");

        let rec1 = sample_record("ASSET-001", "SN001", "AA:BB:CC:DD:EE:01");
        write_records(&path, &[rec1.clone()]);

        let cache = AssetCache::new(path.clone()).unwrap();
        assert_eq!(cache.lookup_by_asset_tag("ASSET-001").len(), 1);

        // Write updated content AND set mtime to 2 seconds in the future
        let rec2 = sample_record("ASSET-002", "SN002", "AA:BB:CC:DD:EE:02");
        write_records(&path, &[rec1.clone(), rec2.clone()]);

        // Advance the file's mtime by 2 seconds so it triggers the ≥1s threshold
        let file = std::fs::File::open(&path).unwrap();
        let current_mtime = file.metadata().unwrap().modified().unwrap();
        let future_mtime = current_mtime + std::time::Duration::from_secs(2);
        let future_filetime = filetime::FileTime::from_system_time(future_mtime);
        filetime::set_file_mtime(&path, future_filetime).unwrap();

        // Next lookup should detect the mtime difference and reload
        let results = cache.lookup_by_asset_tag("ASSET-002");
        assert_eq!(results.len(), 1);
        assert_eq!(results[0], rec2);
    }

    // ── register_serial tests ─────────────────────────────────────────────

    // 13. File doesn't exist → creates file with the serial
    #[test]
    fn test_register_serial_creates_file() {
        let dir = TempDir::new().unwrap();
        let serial_file = dir.path().join("serials.txt");

        register_serial(&serial_file, "SN-NEW").unwrap();

        let contents = std::fs::read_to_string(&serial_file).unwrap();
        assert!(contents.lines().any(|l| l == "SN-NEW"));
    }

    // 14. File exists, serial not present → appends serial
    #[test]
    fn test_register_serial_appends_when_missing() {
        let dir = TempDir::new().unwrap();
        let serial_file = dir.path().join("serials.txt");

        std::fs::write(&serial_file, "EXISTING\n").unwrap();
        register_serial(&serial_file, "SN-ADDED").unwrap();

        let contents = std::fs::read_to_string(&serial_file).unwrap();
        let lines: Vec<&str> = contents.lines().collect();
        assert!(lines.contains(&"EXISTING"));
        assert!(lines.contains(&"SN-ADDED"));
    }

    // 15. File exists, serial already present → no change
    #[test]
    fn test_register_serial_no_duplicate() {
        let dir = TempDir::new().unwrap();
        let serial_file = dir.path().join("serials.txt");

        std::fs::write(&serial_file, "SN-DUP\n").unwrap();
        register_serial(&serial_file, "SN-DUP").unwrap();

        let contents = std::fs::read_to_string(&serial_file).unwrap();
        let count = contents.lines().filter(|l| *l == "SN-DUP").count();
        assert_eq!(count, 1, "serial should appear exactly once");
    }

    // 16. File with comments and blank lines — serial still detected
    #[test]
    fn test_register_serial_detects_through_comments() {
        let dir = TempDir::new().unwrap();
        let serial_file = dir.path().join("serials.txt");

        std::fs::write(&serial_file, "# a comment\n\nSN-EXISTS\n  \n").unwrap();
        register_serial(&serial_file, "SN-EXISTS").unwrap();

        let contents = std::fs::read_to_string(&serial_file).unwrap();
        let count = contents.lines().filter(|l| *l == "SN-EXISTS").count();
        assert_eq!(count, 1, "serial should not be duplicated despite comments/blanks");
    }

    // ── ensure_registered tests ───────────────────────────────────────────

    fn sample_metadata(serial: &str, mac: &str) -> DeviceMetadata {
        DeviceMetadata {
            vendor: "cisco".to_string(),
            flavor: "ios".to_string(),
            mac_addresses: vec![mac.to_string()],
            radio_mac_addresses: vec![],
            sku: "C9300-48P".to_string(),
            serial_number: serial.to_string(),
            platform: Some("C9300-48P".to_string()),
            modules: vec![],
        }
    }

    // 21. New registration on empty file → creates file with one record, returns S0001
    #[tokio::test]
    async fn test_ensure_registered_empty_file() {
        let dir = TempDir::new().unwrap();
        let inv = dir.path().join("inventory.jsonl");
        // Create empty file
        std::fs::write(&inv, "").unwrap();

        let meta = sample_metadata("SN-NEW-001", "AA:BB:CC:DD:EE:01");
        let rec = ensure_registered(&inv, &meta, "ops").await.unwrap();

        assert_eq!(rec.asset_tag, "S0001");
        assert_eq!(rec.serial_number, "SN-NEW-001");
        assert_eq!(rec.owner, "ops");

        // Verify file was written
        let contents = std::fs::read_to_string(&inv).unwrap();
        let lines: Vec<&str> = contents.lines().filter(|l| !l.trim().is_empty()).collect();
        assert_eq!(lines.len(), 1);
        let stored: AssetRecord = serde_json::from_str(lines[0]).unwrap();
        assert_eq!(stored.asset_tag, "S0001");
        assert_eq!(stored.serial_number, "SN-NEW-001");
    }

    // 22. New registration on existing file → appends, gets next tag (S0002)
    #[tokio::test]
    async fn test_ensure_registered_appends_next_tag() {
        let dir = TempDir::new().unwrap();
        let inv = dir.path().join("inventory.jsonl");
        let existing = sample_record("S0001", "SN-EXISTING", "AA:BB:CC:DD:EE:01");
        write_records(&inv, &[existing]);

        let meta = sample_metadata("SN-NEW-002", "AA:BB:CC:DD:EE:02");
        let rec = ensure_registered(&inv, &meta, "ops").await.unwrap();

        assert_eq!(rec.asset_tag, "S0002");
        assert_eq!(rec.serial_number, "SN-NEW-002");

        let contents = std::fs::read_to_string(&inv).unwrap();
        let lines: Vec<&str> = contents.lines().filter(|l| !l.trim().is_empty()).collect();
        assert_eq!(lines.len(), 2);
    }

    // 23. Idempotent — serial already exists → returns existing record, doesn't append
    #[tokio::test]
    async fn test_ensure_registered_idempotent() {
        let dir = TempDir::new().unwrap();
        let inv = dir.path().join("inventory.jsonl");
        let existing = sample_record("S0001", "SN-DUP", "AA:BB:CC:DD:EE:01");
        write_records(&inv, &[existing.clone()]);

        let meta = sample_metadata("SN-DUP", "AA:BB:CC:DD:EE:01");
        let rec = ensure_registered(&inv, &meta, "ops").await.unwrap();

        assert_eq!(rec.asset_tag, "S0001");
        assert_eq!(rec.serial_number, "SN-DUP");

        // File should still have exactly one record
        let contents = std::fs::read_to_string(&inv).unwrap();
        let lines: Vec<&str> = contents.lines().filter(|l| !l.trim().is_empty()).collect();
        assert_eq!(lines.len(), 1, "should not append when serial already exists");
    }

    // 24. Tag generation skips non-S prefixes → file has M0001, S0003 → next is S0004
    #[tokio::test]
    async fn test_ensure_registered_skips_non_s_prefixes() {
        let dir = TempDir::new().unwrap();
        let inv = dir.path().join("inventory.jsonl");
        let rec_m = sample_record("M0001", "SN-MANUAL", "AA:BB:CC:DD:EE:01");
        let rec_s = sample_record("S0003", "SN-S0003", "AA:BB:CC:DD:EE:02");
        write_records(&inv, &[rec_m, rec_s]);

        let meta = sample_metadata("SN-NEXT", "AA:BB:CC:DD:EE:03");
        let rec = ensure_registered(&inv, &meta, "ops").await.unwrap();

        assert_eq!(rec.asset_tag, "S0004");
    }

    // 25. Tag generation handles rollover past 4 digits: S9999 → S10000
    #[tokio::test]
    async fn test_ensure_registered_rollover_past_4_digits() {
        let dir = TempDir::new().unwrap();
        let inv = dir.path().join("inventory.jsonl");
        let rec = sample_record("S9999", "SN-LAST4", "AA:BB:CC:DD:EE:01");
        write_records(&inv, &[rec]);

        let meta = sample_metadata("SN-ROLL", "AA:BB:CC:DD:EE:02");
        let result = ensure_registered(&inv, &meta, "ops").await.unwrap();

        assert_eq!(result.asset_tag, "S10000");
    }

    // 26. Malformed lines skipped during serial check → bad line + good line, new serial appends correctly
    #[tokio::test]
    async fn test_ensure_registered_skips_malformed_lines() {
        let dir = TempDir::new().unwrap();
        let inv = dir.path().join("inventory.jsonl");
        let good = sample_record("S0005", "SN-GOOD", "AA:BB:CC:DD:EE:01");
        let good_json = serde_json::to_string(&good).unwrap();
        std::fs::write(&inv, format!("{{not valid json}}\n{}\n", good_json)).unwrap();

        let meta = sample_metadata("SN-AFTER-BAD", "AA:BB:CC:DD:EE:02");
        let rec = ensure_registered(&inv, &meta, "ops").await.unwrap();

        assert_eq!(rec.asset_tag, "S0006");
        assert_eq!(rec.serial_number, "SN-AFTER-BAD");

        let contents = std::fs::read_to_string(&inv).unwrap();
        let valid_lines: Vec<AssetRecord> = contents
            .lines()
            .filter_map(|l| serde_json::from_str(l).ok())
            .collect();
        assert_eq!(valid_lines.len(), 2);
    }

    // 27. Inventory file doesn't exist → creates it with first record
    #[tokio::test]
    async fn test_ensure_registered_creates_file_if_missing() {
        let dir = TempDir::new().unwrap();
        let inv = dir.path().join("new_inventory.jsonl");
        // File does NOT exist

        let meta = sample_metadata("SN-FIRST", "AA:BB:CC:DD:EE:01");
        let rec = ensure_registered(&inv, &meta, "team").await.unwrap();

        assert_eq!(rec.asset_tag, "S0001");
        assert_eq!(rec.serial_number, "SN-FIRST");
        assert_eq!(rec.owner, "team");

        assert!(inv.exists(), "inventory file should have been created");
        let contents = std::fs::read_to_string(&inv).unwrap();
        let lines: Vec<&str> = contents.lines().filter(|l| !l.trim().is_empty()).collect();
        assert_eq!(lines.len(), 1);
    }

    // 28. Cross-prefix idempotency: serial exists with M-prefix, not re-registered
    #[tokio::test]
    async fn test_ensure_registered_cross_prefix_idempotent() {
        let dir = TempDir::new().unwrap();
        let inv = dir.path().join("inventory.jsonl");

        // Write a record with M-prefix but same serial
        let mut rec = sample_record("M0001", "SN-CROSS", "AABBCCDDEEFF");
        rec.owner = "other-team".to_string();
        write_records(&inv, &[rec.clone()]);

        let meta = sample_metadata("SN-CROSS", "AABBCCDDEEFF");
        let result = ensure_registered(&inv, &meta, "my-team").await.unwrap();

        // Should return the existing M-prefixed record, not create a new S-prefixed one
        assert_eq!(result.asset_tag, "M0001");
        assert_eq!(result.owner, "other-team");

        // File should still have only one record
        let contents = std::fs::read_to_string(&inv).unwrap();
        let lines: Vec<&str> = contents.lines().filter(|l| !l.trim().is_empty()).collect();
        assert_eq!(lines.len(), 1);
    }

    // 29. Modules are carried through from DeviceMetadata to AssetRecord
    #[tokio::test]
    async fn test_ensure_registered_carries_modules() {
        let dir = TempDir::new().unwrap();
        let inv = dir.path().join("inventory.jsonl");

        let mut meta = sample_metadata("SN-MOD", "AABBCCDDEEFF");
        meta.modules = vec![ModuleRecord {
            sku: "C9300-NM-8X".to_string(),
            serial_number: "FCW2345G0CD".to_string(),
            mac_address: None,
        }];

        let rec = ensure_registered(&inv, &meta, "ops").await.unwrap();
        assert_eq!(rec.modules.len(), 1);
        assert_eq!(rec.modules[0].sku, "C9300-NM-8X");
        assert_eq!(rec.modules[0].serial_number, "FCW2345G0CD");
    }

    // 30. Timestamp is valid ISO 8601 UTC
    #[tokio::test]
    async fn test_ensure_registered_timestamp_format() {
        let dir = TempDir::new().unwrap();
        let inv = dir.path().join("inventory.jsonl");

        let meta = sample_metadata("SN-TIME", "AABBCCDDEEFF");
        let rec = ensure_registered(&inv, &meta, "ops").await.unwrap();

        // Should end with Z and be parseable
        assert!(rec.registered_at.ends_with('Z'), "timestamp should be UTC with Z suffix");
        assert!(rec.registered_at.contains('T'), "timestamp should have T separator");
        // Verify it parses as valid RFC 3339
        chrono::DateTime::parse_from_rfc3339(&rec.registered_at)
            .expect("registered_at should be valid RFC 3339");
    }

    // ── seed_whitelist tests ──────────────────────────────────────────────

    fn make_record_json(serial: &str) -> String {
        let rec = sample_record(&format!("ASSET-{}", serial), serial, "AA:BB:CC:DD:EE:FF");
        serde_json::to_string(&rec).unwrap()
    }

    // 17. Inventory has records → whitelist gets all top-level serials
    #[test]
    fn test_seed_whitelist_writes_serials() {
        let dir = TempDir::new().unwrap();
        let inv = dir.path().join("inventory.jsonl");
        let wl = dir.path().join("whitelist.txt");

        std::fs::write(&inv, format!("{}\n{}\n", make_record_json("SN-A"), make_record_json("SN-B"))).unwrap();

        seed_whitelist(&inv, &wl).unwrap();

        let contents = std::fs::read_to_string(&wl).unwrap();
        let lines: Vec<&str> = contents.lines().collect();
        assert!(lines.contains(&"SN-A"));
        assert!(lines.contains(&"SN-B"));
        assert_eq!(lines.len(), 2);
    }

    // 18. Inventory has malformed lines → skipped, good serials still written
    #[test]
    fn test_seed_whitelist_skips_malformed() {
        let dir = TempDir::new().unwrap();
        let inv = dir.path().join("inventory.jsonl");
        let wl = dir.path().join("whitelist.txt");

        let good = make_record_json("SN-GOOD");
        std::fs::write(&inv, format!("{}\n{{not valid}}\n{}\n", good, make_record_json("SN-ALSO-GOOD"))).unwrap();

        seed_whitelist(&inv, &wl).unwrap();

        let contents = std::fs::read_to_string(&wl).unwrap();
        let lines: Vec<&str> = contents.lines().collect();
        assert!(lines.contains(&"SN-GOOD"));
        assert!(lines.contains(&"SN-ALSO-GOOD"));
        assert_eq!(lines.len(), 2);
    }

    // 19. Inventory doesn't exist → empty whitelist file
    #[test]
    fn test_seed_whitelist_no_inventory_writes_empty() {
        let dir = TempDir::new().unwrap();
        let inv = dir.path().join("nonexistent_inventory.jsonl");
        let wl = dir.path().join("whitelist.txt");

        seed_whitelist(&inv, &wl).unwrap();

        let contents = std::fs::read_to_string(&wl).unwrap();
        assert!(contents.is_empty(), "whitelist should be empty when inventory missing");
    }

    // 20. Module serials NOT included in whitelist
    #[test]
    fn test_seed_whitelist_excludes_module_serials() {
        let dir = TempDir::new().unwrap();
        let inv = dir.path().join("inventory.jsonl");
        let wl = dir.path().join("whitelist.txt");

        let mut rec = sample_record("ASSET-001", "SN-TOPLEVEL", "AA:BB:CC:DD:EE:01");
        rec.modules = vec![
            ModuleRecord {
                sku: "MOD-SKU".to_string(),
                serial_number: "SN-MODULE".to_string(),
                mac_address: None,
            },
        ];
        let line = serde_json::to_string(&rec).unwrap();
        std::fs::write(&inv, format!("{}\n", line)).unwrap();

        seed_whitelist(&inv, &wl).unwrap();

        let contents = std::fs::read_to_string(&wl).unwrap();
        let lines: Vec<&str> = contents.lines().collect();
        assert!(lines.contains(&"SN-TOPLEVEL"), "top-level serial should be present");
        assert!(!lines.contains(&"SN-MODULE"), "module serial must NOT be in whitelist");
        assert_eq!(lines.len(), 1);
    }

    // ── parse_base_mac tests ──────────────────────────────────────────────

    const STACK_SHOW_VERSION: &str = "\
cisco WS-C3850-24T (MIPS) processor (revision V01) with 4194304K bytes of memory.
Processor board ID FOC2001A1BB

Base ethernet MAC Address       : aa:bb:cc:00:11:22

Switch  Ports    Model                Serial No.   MAC address     Hw Ver.       Sw Ver.
------  -----   ---------             -----------  --------------  -------       --------
 1      28     WS-C3850-24T          FOC2001A1BB  aa:bb:cc:00:11:22  V01         16.12.5
 2      28     WS-C3850-24T          FOC2001A1CC  aa:bb:cc:00:22:33  V01         16.12.5
";

    const STANDALONE_SHOW_VERSION: &str = "\
Switch  Ports    Model                Serial No.   MAC address     Hw Ver.       Sw Ver.
------  -----   ---------             -----------  --------------  -------       --------
*    1 26    WS-C3560-24TS             FOC1234X0AB  AA:BB:CC:DD:EE:FF  V02         15.0(2)SE11
";

    const NO_TABLE_SHOW_VERSION: &str = "\
cisco WS-C2960-24TT-L (PowerPC405) processor
Base ethernet MAC Address       : 00:1A:2B:3C:4D:5E
";

    // 31. Standard line → returns normalized MAC
    #[test]
    fn test_parse_base_mac_standard() {
        let result = parse_base_mac(STACK_SHOW_VERSION);
        assert_eq!(result, Some("AABBCC001122".to_string()));
    }

    // 32. Mixed case in MAC → normalized to uppercase no delimiters
    #[test]
    fn test_parse_base_mac_mixed_case() {
        let result = parse_base_mac(NO_TABLE_SHOW_VERSION);
        assert_eq!(result, Some("001A2B3C4D5E".to_string()));
    }

    // 33. No base MAC line → returns None
    #[test]
    fn test_parse_base_mac_none() {
        let result = parse_base_mac(STANDALONE_SHOW_VERSION);
        assert_eq!(result, None);
    }

    // 34. Extra whitespace around separator → still parses
    #[test]
    fn test_parse_base_mac_extra_whitespace() {
        let input = "Base ethernet MAC Address          :    11:22:33:44:55:66\n";
        let result = parse_base_mac(input);
        assert_eq!(result, Some("112233445566".to_string()));
    }

    // ── parse_switch_table tests ──────────────────────────────────────────

    // 35. Two-member stack → returns 2 entries with correct fields
    #[test]
    fn test_parse_switch_table_two_member_stack() {
        let entries = parse_switch_table(STACK_SHOW_VERSION);
        assert_eq!(entries.len(), 2);

        assert_eq!(entries[0].switch_number, 1);
        assert_eq!(entries[0].ports, 28);
        assert_eq!(entries[0].model, "WS-C3850-24T");
        assert_eq!(entries[0].serial, "FOC2001A1BB");
        assert_eq!(entries[0].mac_address, "AABBCC001122");
        assert_eq!(entries[0].hw_ver, "V01");
        assert_eq!(entries[0].sw_ver, "16.12.5");

        assert_eq!(entries[1].switch_number, 2);
        assert_eq!(entries[1].ports, 28);
        assert_eq!(entries[1].model, "WS-C3850-24T");
        assert_eq!(entries[1].serial, "FOC2001A1CC");
        assert_eq!(entries[1].mac_address, "AABBCC002233");
        assert_eq!(entries[1].hw_ver, "V01");
        assert_eq!(entries[1].sw_ver, "16.12.5");
    }

    // 36. Single row (standalone) → returns empty Vec
    #[test]
    fn test_parse_switch_table_standalone_returns_empty() {
        let entries = parse_switch_table(STANDALONE_SHOW_VERSION);
        assert!(entries.is_empty(), "standalone device should return empty Vec");
    }

    // 37. No table at all → returns empty Vec
    #[test]
    fn test_parse_switch_table_no_table_returns_empty() {
        let entries = parse_switch_table(NO_TABLE_SHOW_VERSION);
        assert!(entries.is_empty(), "output with no table should return empty Vec");
    }

    // 38. Active switch marked with '*' → star stripped, number parsed correctly
    #[test]
    fn test_parse_switch_table_star_stripped() {
        // Use a two-member stack so it isn't treated as standalone
        let input = "\
Switch  Ports    Model                Serial No.   MAC address     Hw Ver.       Sw Ver.
------  -----   ---------             -----------  --------------  -------       --------
*    1 28    WS-C3850-24T          FOC2001A1BB  aa:bb:cc:00:11:22  V01         16.12.5
 2      28     WS-C3850-24T          FOC2001A1CC  aa:bb:cc:00:22:33  V01         16.12.5
";
        let entries = parse_switch_table(input);
        assert_eq!(entries.len(), 2);
        assert_eq!(entries[0].switch_number, 1, "star should be stripped");
    }

    // 39. MAC addresses are normalized in results
    #[test]
    fn test_parse_switch_table_mac_normalized() {
        let entries = parse_switch_table(STACK_SHOW_VERSION);
        assert_eq!(entries.len(), 2);
        // Verify normalized (uppercase, no delimiters)
        assert_eq!(entries[0].mac_address, "AABBCC001122");
        assert_eq!(entries[1].mac_address, "AABBCC002233");
    }

    // 40. Malformed row with < 7 tokens is skipped
    #[test]
    fn test_parse_switch_table_malformed_row_skipped() {
        let input = "\
Switch  Ports    Model                Serial No.   MAC address     Hw Ver.       Sw Ver.
------  -----   ---------             -----------  --------------  -------       --------
 1      28     WS-C3850-24T          FOC2001A1BB  aa:bb:cc:00:11:22  V01         16.12.5
 2      28
 3      28     WS-C3850-24T          FOC2001A1DD  aa:bb:cc:00:33:44  V01         16.12.5
";
        let entries = parse_switch_table(input);
        // Row 2 is malformed (only 2 tokens), should be skipped; rows 1 and 3 parsed
        assert_eq!(entries.len(), 2);
        assert_eq!(entries[0].switch_number, 1);
        assert_eq!(entries[1].switch_number, 3);
    }

    // 41. parse_base_mac with dash-delimited MAC
    #[test]
    fn test_parse_base_mac_dash_delimited() {
        let input = "Base ethernet MAC Address       : AA-BB-CC-DD-EE-FF\n";
        assert_eq!(parse_base_mac(input), Some("AABBCCDDEEFF".to_string()));
    }

    // 42. parse_base_mac with dot-delimited MAC (Cisco format)
    #[test]
    fn test_parse_base_mac_dot_delimited() {
        let input = "Base ethernet MAC Address       : aabb.ccdd.eeff\n";
        assert_eq!(parse_base_mac(input), Some("AABBCCDDEEFF".to_string()));
    }

    // 43. Header at EOF with no data rows
    #[test]
    fn test_parse_switch_table_header_at_eof() {
        let input = "\
Switch  Ports    Model                Serial No.   MAC address     Hw Ver.       Sw Ver.
------  -----   ---------             -----------  --------------  -------       --------
";
        let entries = parse_switch_table(input);
        assert!(entries.is_empty());
    }

    // ── build_metadata tests ──────────────────────────────────────────────

    const STANDALONE_SHOW_VERSION_BM: &str = "\
switch1 uptime is 2 weeks
System image file is \"flash:c3560-ipbasek9.bin\"
cisco WS-C3560-24TS (APM86XXX) processor
Processor board ID FOC1234X0AB
Base ethernet MAC Address       : AA:BB:CC:DD:EE:FF
Model number                    : WS-C3560-24TS
System serial number            : FOC1234X0AB
Switch  Ports    Model                Serial No.   MAC address     Hw Ver.       Sw Ver.
------  -----   ---------             -----------  --------------  -------       --------
*    1 26    WS-C3560-24TS             FOC1234X0AB  AA:BB:CC:DD:EE:FF  V02         15.0(2)SE11
";

    const STANDALONE_SHOW_INVENTORY_BM: &str = "\
NAME: \"1\", DESCR: \"WS-C3560-24TS\"
PID: WS-C3560-24TS , VID: V02  , SN: FOC1234X0AB
";

    const STACK_SHOW_VERSION_BM: &str = "\
switch-stack uptime is 1 week
System image file is \"flash:packages.conf\"
cisco WS-C3850-24T (MIPS) processor
Processor board ID FOC2001A1BB
Base ethernet MAC Address       : aa:bb:cc:00:11:22
Model number                    : WS-C3850-24T
System serial number            : FOC2001A1BB
Switch  Ports    Model                Serial No.   MAC address     Hw Ver.       Sw Ver.
------  -----   ---------             -----------  --------------  -------       --------
 1      28     WS-C3850-24T          FOC2001A1BB  aa:bb:cc:00:11:22  V01         16.12.5
 2      28     WS-C3850-24T          FOC2001A1CC  aa:bb:cc:00:22:33  V01         16.12.5
";

    const STACK_SHOW_INVENTORY_BM: &str = "\
NAME: \"Switch 1\", DESCR: \"WS-C3850-24T\"
PID: WS-C3850-24T  , VID: V01  , SN: FOC2001A1BB

NAME: \"Switch 2\", DESCR: \"WS-C3850-24T\"
PID: WS-C3850-24T  , VID: V01  , SN: FOC2001A1CC

NAME: \"Switch 1 - Power Supply A\", DESCR: \"CAB-TA-NA\"
PID: CAB-TA-NA      , VID: V01  , SN: LIT19381A00
";

    // 44. Standalone device — base MAC present, inventory has chassis
    #[test]
    fn test_build_metadata_standalone() {
        let result = build_metadata(
            STANDALONE_SHOW_VERSION_BM,
            STANDALONE_SHOW_INVENTORY_BM,
            "FOC1234X0AB",
        )
        .unwrap();
        assert_eq!(result.len(), 1);
        let m = &result[0];
        assert_eq!(m.serial_number, "FOC1234X0AB");
        assert_eq!(m.vendor, "cisco");
        assert_eq!(m.flavor, "ios");
        assert_eq!(m.mac_addresses, vec!["AABBCCDDEEFF"]);
        assert_eq!(m.sku, "WS-C3560-24TS");
        assert_eq!(m.platform, Some("WS-C3560-24TS".to_string()));
        assert!(m.modules.is_empty());
    }

    // 45. Stack device — per-member MACs, inventory matched by serial
    #[test]
    fn test_build_metadata_stack() {
        let result = build_metadata(
            STACK_SHOW_VERSION_BM,
            STACK_SHOW_INVENTORY_BM,
            "FOC2001A1BB",
        )
        .unwrap();
        assert_eq!(result.len(), 2);

        let m0 = &result[0];
        assert_eq!(m0.serial_number, "FOC2001A1BB");
        assert_eq!(m0.vendor, "cisco");
        assert_eq!(m0.flavor, "ios");
        assert_eq!(m0.mac_addresses, vec!["AABBCC001122"]);
        assert_eq!(m0.sku, "WS-C3850-24T");

        let m1 = &result[1];
        assert_eq!(m1.serial_number, "FOC2001A1CC");
        assert_eq!(m1.mac_addresses, vec!["AABBCC002233"]);
        assert_eq!(m1.sku, "WS-C3850-24T");
    }

    // 46. Serial verification fails — expected serial doesn't match → error
    #[test]
    fn test_build_metadata_serial_mismatch_error() {
        let err = build_metadata(
            STANDALONE_SHOW_VERSION_BM,
            STANDALONE_SHOW_INVENTORY_BM,
            "WRONGSERIAL",
        )
        .unwrap_err();
        assert!(
            err.to_string().contains("serial"),
            "error should mention serial: {}",
            err
        );
    }

    // 47. Serial verification via switch table — primary doesn't match but member does
    #[test]
    fn test_build_metadata_serial_via_switch_table() {
        // FOC2001A1CC is the second member; supplying it as expected_serial should succeed
        let result = build_metadata(
            STACK_SHOW_VERSION_BM,
            STACK_SHOW_INVENTORY_BM,
            "FOC2001A1CC",
        )
        .unwrap();
        assert_eq!(result.len(), 2);
    }

    // 48. Missing base MAC for standalone → error
    #[test]
    fn test_build_metadata_standalone_missing_base_mac() {
        let show_version_no_mac = "\
switch1 uptime is 2 weeks
System image file is \"flash:c3560-ipbasek9.bin\"
Model number                    : WS-C3560-24TS
System serial number            : FOC1234X0AB
";
        let err = build_metadata(
            show_version_no_mac,
            STANDALONE_SHOW_INVENTORY_BM,
            "FOC1234X0AB",
        )
        .unwrap_err();
        assert!(
            err.to_string().to_lowercase().contains("mac"),
            "error should mention MAC: {}",
            err
        );
    }

    // 49. Stack member missing MAC → that member skipped (but others returned)
    #[test]
    fn test_build_metadata_stack_member_missing_mac_skipped() {
        // Second member has empty MAC address field
        let show_version_partial_mac = "\
switch-stack uptime is 1 week
System image file is \"flash:packages.conf\"
Model number                    : WS-C3850-24T
System serial number            : FOC2001A1BB
Switch  Ports    Model                Serial No.   MAC address     Hw Ver.       Sw Ver.
------  -----   ---------             -----------  --------------  -------       --------
 1      28     WS-C3850-24T          FOC2001A1BB  aa:bb:cc:00:11:22  V01         16.12.5
 2      28     WS-C3850-24T          FOC2001A1CC                    V01         16.12.5
";
        let result = build_metadata(
            show_version_partial_mac,
            STACK_SHOW_INVENTORY_BM,
            "FOC2001A1BB",
        );
        // Either succeeds with 1 member or fails — both acceptable,
        // but if it succeeds it must not include the MAC-less member
        if let Ok(r) = result {
            assert_eq!(r.len(), 1);
            assert_eq!(r[0].serial_number, "FOC2001A1BB");
        }
        // If it errs, that's also fine (all-skipped case would err)
    }

    // 50. All stack members missing MAC → error
    #[test]
    fn test_build_metadata_all_stack_members_missing_mac_error() {
        let show_version_no_macs = "\
switch-stack uptime is 1 week
System image file is \"flash:packages.conf\"
Model number                    : WS-C3850-24T
System serial number            : FOC2001A1BB
Switch  Ports    Model                Serial No.   MAC address     Hw Ver.       Sw Ver.
------  -----   ---------             -----------  --------------  -------       --------
 1      28     WS-C3850-24T          FOC2001A1BB                    V01         16.12.5
 2      28     WS-C3850-24T          FOC2001A1CC                    V01         16.12.5
";
        let err = build_metadata(
            show_version_no_macs,
            STACK_SHOW_INVENTORY_BM,
            "FOC2001A1BB",
        )
        .unwrap_err();
        assert!(
            err.to_string().len() > 0,
            "should return an error when all members have no MAC"
        );
    }

    // 51. Inventory fallback to switch table Model for SKU when no inventory match
    #[test]
    fn test_build_metadata_stack_sku_fallback_to_switch_table_model() {
        // Inventory has items but none matching stack member serials → SKU falls back to switch table Model
        let inv_no_match = "\
NAME: \"Unrelated\", DESCR: \"Something\"
PID: UNRELATED-PID  , VID: V01  , SN: UNRELATED-SN
";
        let result = build_metadata(
            STACK_SHOW_VERSION_BM,
            inv_no_match,
            "FOC2001A1BB",
        )
        .unwrap();
        assert_eq!(result.len(), 2);
        assert_eq!(result[0].sku, "WS-C3850-24T");
        assert_eq!(result[1].sku, "WS-C3850-24T");
    }

    // 52. Modules assigned to preceding chassis member (power supply → member 1)
    #[test]
    fn test_build_metadata_stack_modules_assigned_to_preceding_member() {
        let result = build_metadata(
            STACK_SHOW_VERSION_BM,
            STACK_SHOW_INVENTORY_BM,
            "FOC2001A1BB",
        )
        .unwrap();
        // "Switch 1 - Power Supply A" SN LIT19381A00 should be a module of member 1
        let m0 = &result[0];
        assert_eq!(m0.modules.len(), 1);
        assert_eq!(m0.modules[0].serial_number, "LIT19381A00");
        assert_eq!(m0.modules[0].sku, "CAB-TA-NA");
        // Member 2 should have no modules
        assert!(result[1].modules.is_empty());
    }

    // 53. Platform is None when switch table Model is empty
    #[test]
    fn test_build_metadata_platform_none_when_empty() {
        let show_version_empty_model = "\
switch1 uptime is 2 weeks
System image file is \"flash:c3560-ipbasek9.bin\"
Processor board ID FOC1234X0AB
Base ethernet MAC Address       : AA:BB:CC:DD:EE:FF
System serial number            : FOC1234X0AB
";
        let result = build_metadata(
            show_version_empty_model,
            STANDALONE_SHOW_INVENTORY_BM,
            "FOC1234X0AB",
        )
        .unwrap();
        assert_eq!(result.len(), 1);
        assert_eq!(result[0].platform, None);
    }

    // 54. vendor and flavor are always "cisco" and "ios"
    #[test]
    fn test_build_metadata_vendor_flavor() {
        let result = build_metadata(
            STANDALONE_SHOW_VERSION_BM,
            STANDALONE_SHOW_INVENTORY_BM,
            "FOC1234X0AB",
        )
        .unwrap();
        assert_eq!(result[0].vendor, "cisco");
        assert_eq!(result[0].flavor, "ios");
    }

    // 55. "ANY" serial skips serial verification
    #[test]
    fn test_build_metadata_any_serial_skips_check() {
        // Use a serial that doesn't match the device at all — "ANY" should bypass
        let result = build_metadata(
            STANDALONE_SHOW_VERSION_BM,
            STANDALONE_SHOW_INVENTORY_BM,
            "ANY",
        )
        .unwrap();
        assert_eq!(result.len(), 1);
        // Should use the actual device serial, not "ANY"
        assert_eq!(result[0].serial_number, "FOC1234X0AB");
    }

    // 56. "ANY" serial works for stacks too
    #[test]
    fn test_build_metadata_any_serial_stack() {
        let result = build_metadata(
            STACK_SHOW_VERSION_BM,
            STACK_SHOW_INVENTORY_BM,
            "ANY",
        )
        .unwrap();
        assert_eq!(result.len(), 2);
        assert_eq!(result[0].serial_number, "FOC2001A1BB");
        assert_eq!(result[1].serial_number, "FOC2001A1CC");
    }

    // 57. Empty inventory → error
    #[test]
    fn test_build_metadata_empty_inventory_error() {
        let result = build_metadata(STANDALONE_SHOW_VERSION_BM, "", "FOC1234X0AB");
        assert!(result.is_err());
        let err = result.unwrap_err().to_string();
        assert!(err.contains("no parseable entries"));
    }

    // 56. Standalone modules from inventory
    #[test]
    fn test_build_metadata_standalone_modules() {
        let inv = "\
NAME: \"1\", DESCR: \"WS-C3560-24TS\"
PID: WS-C3560-24TS , VID: V02  , SN: FOC1234X0AB

NAME: \"GigabitEthernet0/1\", DESCR: \"SFP Module\"
PID: SFP-GE-T      , VID: V01  , SN: MOD001

NAME: \"GigabitEthernet0/2\", DESCR: \"SFP Module\"
PID: SFP-GE-T      , VID: V01  , SN: MOD002
";
        let result = build_metadata(STANDALONE_SHOW_VERSION_BM, inv, "FOC1234X0AB").unwrap();
        assert_eq!(result.len(), 1);
        assert_eq!(result[0].modules.len(), 2);
        assert_eq!(result[0].modules[0].sku, "SFP-GE-T");
        assert_eq!(result[0].modules[0].serial_number, "MOD001");
        assert_eq!(result[0].modules[1].serial_number, "MOD002");
    }

    // 57. Stack module before first chassis → assigned to first member
    #[test]
    fn test_build_metadata_stack_module_before_chassis() {
        // Inventory with a module before the first Switch entry
        let inv = "\
NAME: \"Power Supply 0\", DESCR: \"PSU\"
PID: PWR-C1-715W    , VID: V01  , SN: PSU001

NAME: \"Switch 1\", DESCR: \"WS-C3850-24T\"
PID: WS-C3850-24T  , VID: V01  , SN: FOC2001A1BB

NAME: \"Switch 2\", DESCR: \"WS-C3850-24T\"
PID: WS-C3850-24T  , VID: V01  , SN: FOC2001A1CC
";
        let result = build_metadata(STACK_SHOW_VERSION_BM, inv, "FOC2001A1BB").unwrap();
        assert_eq!(result.len(), 2);
        // PSU module should be assigned to first member (FOC2001A1BB)
        assert_eq!(result[0].modules.len(), 1);
        assert_eq!(result[0].modules[0].sku, "PWR-C1-715W");
        assert_eq!(result[0].modules[0].serial_number, "PSU001");
    }

    // ── run() startup whitelist seeding (O_CREAT|O_EXCL) ──────────────────

    /// Verify that create_new succeeds on a missing file (seeding path) and
    /// fails with AlreadyExists on an existing file (skip-seeding path).
    #[test]
    fn test_run_startup_creates_whitelist_once() {
        let dir = TempDir::new().unwrap();
        let serial_file = dir.path().join("serials.txt");
        let inventory_path = dir.path().join("inventory.jsonl");

        // Write a one-record inventory so seed_whitelist has something to write.
        {
            let record = AssetRecord {
                asset_tag: "S0001".to_string(),
                vendor: "cisco".to_string(),
                flavor: "ios".to_string(),
                mac_addresses: vec!["AABBCCDDEEFF".to_string()],
                radio_mac_addresses: vec![],
                sku: "C9300-48P".to_string(),
                serial_number: "FOC1111SEED".to_string(),
                platform: Some("C9300-48P".to_string()),
                owner: "TestOwner".to_string(),
                registered_at: "2024-01-01T00:00:00Z".to_string(),
                modules: vec![],
            };
            let mut f = std::fs::File::create(&inventory_path).unwrap();
            writeln!(f, "{}", serde_json::to_string(&record).unwrap()).unwrap();
        }

        // First attempt: file absent → create_new succeeds → seed_whitelist runs.
        match OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&serial_file)
        {
            Ok(_file) => {
                seed_whitelist(&inventory_path, &serial_file).unwrap();
            }
            Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => {
                panic!("expected file to be created, but AlreadyExists was returned");
            }
            Err(e) => panic!("unexpected error: {}", e),
        }

        // Whitelist should now contain the seeded serial.
        let contents = std::fs::read_to_string(&serial_file).unwrap();
        assert!(
            contents.lines().any(|l| l.trim() == "FOC1111SEED"),
            "seeded serial not found in whitelist"
        );

        // Second attempt: file exists → create_new returns AlreadyExists.
        match OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&serial_file)
        {
            Ok(_) => panic!("expected AlreadyExists, but file was created again"),
            Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => {
                // Correct: skip seeding
            }
            Err(e) => panic!("unexpected error: {}", e),
        }

        // Contents should be unchanged after the second attempt.
        let contents2 = std::fs::read_to_string(&serial_file).unwrap();
        assert_eq!(contents, contents2, "whitelist should not change on second startup");
    }
}
