# ayciam — Automatic Asset Discovery Specification

## Overview

ayciam is a library and thin wrapper binary that performs automatic asset discovery for Cisco IOS devices. It polls the aycallhome unknown devices list, connects to each unknown device, extracts hardware metadata, assigns an asset tag, and registers the device in a shared JSONL inventory file and the aycallhome serial whitelist.

## Architecture

- **Library crate** (`lib.rs`): Exposes an async `run()` main loop and fine-grained low-level functions.
- **Binary crate** (`main.rs`): Thin CLI wrapper that parses arguments, sets up the runtime, and calls `run()`.

## Data Structures

### DeviceMetadata

Intermediate struct returned by device discovery (before asset tag assignment). For stacked switches, `discover_device` returns one `DeviceMetadata` per stack member.

```rust
#[derive(Clone, Debug)]
struct DeviceMetadata {
    vendor: String,                    // Always "cisco" for this tool
    flavor: String,                    // Always "ios" for this tool
    mac_addresses: Vec<String>,       // Normalized: uppercase, no delimiters
    radio_mac_addresses: Vec<String>,  // Normalized; empty for now
    sku: String,                       // Chassis PID
    serial_number: String,
    platform: Option<String>,          // Model number from show version (e.g., "C9300-48P"); advisory field
    modules: Vec<ModuleRecord>,
}
```

### AssetRecord

Full inventory record, written to the JSONL file.

```rust
#[derive(Serialize, Deserialize, Clone, Debug)]
struct AssetRecord {
    asset_tag: String,
    vendor: String,                    // Always "cisco" for this tool
    flavor: String,                    // Always "ios" for this tool
    mac_addresses: Vec<String>,       // Normalized: uppercase, no delimiters
    radio_mac_addresses: Vec<String>,  // Normalized; empty for now
    sku: String,                       // Chassis PID
    serial_number: String,
    platform: Option<String>,          // Model number from show version (e.g., "C9300-48P"); advisory field
    owner: String,
    registered_at: String,             // ISO 8601 UTC timestamp (e.g., "2026-04-02T14:30:00Z")
    modules: Vec<ModuleRecord>,
}
```

### ModuleRecord

```rust
#[derive(Serialize, Deserialize, Clone, Debug)]
struct ModuleRecord {
    sku: String,           // PID from show inventory
    serial_number: String,
    mac_address: Option<String>,  // Normalized, if available
}
```

### AssetCache

Interior-mutable cache for fast asset lookups from the JSONL inventory file.

```rust
struct AssetCache {
    // Interior mutability (e.g., RwLock) — no &mut self on any method
    inner: RwLock<AssetCacheInner>,
    inventory_path: PathBuf,
}

struct AssetCacheInner {
    last_mtime: SystemTime,
    records: Vec<AssetRecord>,
    by_asset_tag: HashMap<String, Vec<usize>>,
    by_mac: HashMap<String, Vec<usize>>,          // Normalized MAC -> record indices
    by_serial: HashMap<String, Vec<usize>>,
    by_radio_mac: HashMap<String, Vec<usize>>,     // Normalized MAC -> record indices
}
```

**Behavior:**
- `new()` eagerly loads the inventory file and builds indexes. If the file does not exist, the cache starts empty. Malformed JSONL lines are skipped with a warning that includes the offending line content.
- On any lookup, check the file's mtime. If the file's mtime is at least 1 second newer than the mtime recorded when the cache was last loaded, reload and rebuild indexes.
- `invalidate()` forces the next lookup to reload from disk, regardless of mtime. Used by `run()` after `ensure_registered` to ensure the cache reflects newly-added records.
- All MAC lookups normalize input (strip delimiters, uppercase) before searching.
- No `&mut self` in any public method signature — safe for parallel use.
- Lookups return cloned `AssetRecord` values.
- Used by `run()` internally (to skip already-registered devices without taking a flock) and also available to external library consumers for ad-hoc lookups.

**Filesystem assumption**: The inventory file must be on a local or flock-compatible filesystem. Advisory flock is not reliable on all NFS implementations.

## MAC Address Normalization

All MAC addresses are normalized to **uppercase with no delimiters** (e.g., `AABBCCDDEEFF`).

Input may contain colons (`:`), dashes (`-`), dots (`.`), and mixed case. All delimiters are stripped and the result is uppercased.

Applies to: base MACs, radio MACs, module MACs, and lookup queries.

## CLI Interface

```
ayciam [OPTIONS]

Options:
  --unknown-url <URL>         ayurl source for aycallhome unknown devices list (required)
  --inventory-file <PATH>     Path to shared JSONL asset inventory file (required)
  --serial-file <PATH>        Path to local serial whitelist file (required)
  --poll-interval <SECONDS>   Polling interval in seconds (default: 5)
  --owner <STRING>            Owner for new assets (default: "Default owner")
```

**Credentials** are read from environment variables:
- `IOS_USERNAME`
- `IOS_PASSWORD`

### RunConfig

```rust
#[derive(Debug)]
struct RunConfig {
    unknown_url: String,
    inventory_path: PathBuf,
    serial_file: PathBuf,
    poll_interval: Duration,
    owner: String,
    username: String,
    password: String,
}
```

## Main Loop (`run()`)

The async `run()` function executes the following:

**Startup:**
1. Attempt to create the serial whitelist file using `O_CREAT | O_EXCL` (atomic create-if-absent). If created, write all top-level `serial_number` fields from the existing inventory file (one per line, skipping malformed JSONL lines with a warning; module serials are not included). If the inventory file also does not exist, leave the whitelist empty. If the file already exists (`EEXIST`), skip seeding. This ensures that if the whitelist is lost or recreated, all previously inventoried devices are immediately marked as known to aycallhome, and concurrent startups are safe.

**Loop:**
1. **Poll** the unknown devices list from `unknown_url` via ayurl. The response is a JSON array of `aycallhome::Device` objects (as written by `aycallhome::save_devices`).
2. **For each unknown device** (processed sequentially):
   a. **Resolve IP**: Get the device's IP address from the unknown devices list (prefer IPv6, fall back to IPv4). Skip address families where the IP is `None`.
   b. **Connect**: Use ayclic to connect to the device. Try only available address families, in priority order:
      1. IPv6 SSH (port 22) — only if `last_ipv6` is Some
      2. IPv6 Telnet (port 23) — only if `last_ipv6` is Some
      3. IPv4 SSH (port 22) — only if `last_ipv4` is Some
      4. IPv4 Telnet (port 23) — only if `last_ipv4` is Some

      **Timeouts**: 10-second timeout per connection attempt. On connection error (not timeout), sleep 1 second before trying the next attempt.

      If all connection attempts fail, log a warning and skip to the next device.
   c. **Run `show version`** (once — output is reused for verification and metadata extraction). **Command timeout**: 30 seconds per command (`show version`, `show inventory`). If a command times out, log a warning, disconnect, and skip to the next device.
   d. **Verify serial**: Parse the `show version` output using `aycfggen::parse_show_version`. If it returns `None` or the `serial_number` field is empty, log an error and skip the device. Check that `device.serial` matches the parsed primary serial. If it does not match, parse the switch table from `show version` as a fallback — if `device.serial` matches any member serial in the switch table, accept the device (a non-primary stack member called home). If `device.serial` matches neither the primary serial nor any switch table member serial, log a warning, disconnect, and skip to the next device.
   e. **Extract metadata** — returns a `Vec<DeviceMetadata>` (one entry for standalone devices, multiple for stacks):
      - **Primary serial and platform** from `show version`: Use `aycfggen::parse_show_version` (reuse the result from step 2d). This extracts the primary serial number only (`System serial number` / `Processor board ID` line) and platform (`Model number` line). Per-member serials and MACs for stacks come from the switch table (see below).
      - **Base MAC address** from `show version` (standalone only): Parse the "Base ethernet MAC Address" line locally (aycfggen does not extract MACs). For standalone devices, if absent, log a warning and skip the device; a base MAC is always required. For stacks, per-member MACs come from the switch table instead. The extraction is designed so per-SKU overrides can be introduced later.
      - **Stack members** from `show version`: Parse the switch table at the bottom of `show version` output (columns: Switch, Ports, Model, Serial No., MAC address, Hw Ver., Sw Ver.). If the table has more than one row, this is a stack — each row yields a separate `DeviceMetadata` with the member's serial, MAC (normalized), and model. If any stack member is missing a MAC in the switch table, log a warning and skip that member. If all members are skipped (no valid MACs), log an error and skip the device. If the table has one row or is absent, treat as a standalone device using the primary serial and base MAC.
      - **Inventory** from `show inventory`: Use `aycfggen::parse_show_inventory` which returns `Vec<InventoryItem>` with `name`, `description`, `pid`, `serial`, and `slot` fields. If `show inventory` yields no parseable entries, log an error (including the device serial and raw output) and skip the device.
        - **Standalone devices**: The first inventory item is the chassis (its PID becomes `sku`), regardless of its `slot` value. All remaining items are modules.
        - **Stacks**: Inventory items are matched to `DeviceMetadata` entries by serial number (joining the inventory item's `serial` against the switch table member's serial). Items whose serial matches a stack member provide the `sku` for that member. If a stack member has no matching inventory item, fall back to the Model column from the switch table as `sku` and log a warning. Items without a matching stack member serial are modules — assigned to the most recent preceding chassis item's stack member (or the first stack member if no chassis item has been seen yet).
        - Module MACs: `show inventory` does not include MAC addresses, so `mac_address` is always `None` for now.
      - **Platform**: For standalone devices, use the `Model number` field from `aycfggen::parse_show_version`. For stack members, use the Model column from the switch table row for that member (allows mixed-model stacks). If the value is empty, set `platform` to `None`. This is an advisory/experimental field — platform family normalization may be refined in a future iteration. Note: `sku` (from `show inventory`) and `platform` (from `show version` / switch table) can legitimately differ on some platforms.
      - Radio MAC addresses: leave empty for now.
   f. **Ensure registered** — for each `DeviceMetadata` in the returned Vec:
      First, check the `AssetCache` for the serial (`lookup_by_serial`). If found, use the cached record and skip to step 2g for this member. Otherwise, call `ensure_registered` which, under advisory flock (with a 10-second timeout — if the flock cannot be acquired, log a warning and skip the device) on the inventory file descriptor itself (no separate lock file):
      1. Reads the inventory file, skipping malformed JSONL lines with a warning (including the offending line content). Checks if the serial already exists (regardless of asset tag prefix — serial numbers are unique across all prefixes). If so, returns the existing `AssetRecord`.
      2. If not, generates the next `Sxxxx` asset tag (scanning only `S`-prefixed tags to find the max, increment, zero-pad to min 4 digits).
      3. Writes the new `AssetRecord` as a single JSON line via `O_APPEND` (within the flock-held critical section; `O_APPEND` is redundant but harmless as a defense-in-depth measure).
      4. Returns the new `AssetRecord`.
      After calling `ensure_registered`, call `invalidate()` on the `AssetCache` to ensure subsequent lookups reflect the new record.
   g. **Write serial to whitelist** — for each member's serial: Read the serial whitelist file and check if the serial is already present. If not, append it on its own line via `O_APPEND` (matching aycallhome's plain-text whitelist format: one serial per line). If already present, do nothing. Duplicate lines in the whitelist are tolerable — aycallhome consumers parse into a set.
3. **Sleep** for `poll_interval`.
4. **Repeat** from step 1.

**Note on deployment**: The serial whitelist file should be the same file that aycallhome reads via its `--serial-url` (typically a `file://` URL). This ensures that newly registered serials take effect on aycallhome's next whitelist refresh.

## Error Handling

- **Poll failure**: If `fetch_unknown` fails (network error, parse error), log a warning and sleep until the next poll cycle. Note: `aycallhome::load_devices_ordered` silently returns an empty map on errors — an empty result is not treated as fatal.
- **Device unreachable**: Log warning, skip, move to next device. Will be retried on the next poll cycle.
- **Serial mismatch**: Log warning, disconnect, skip. Will be retried on the next poll cycle.
- **Unparseable `show version`**: If `parse_show_version` returns `None` or an empty serial, log an error, disconnect, and skip.
- **Any other per-device error**: Log, skip, continue with next device.
- **Inventory file or whitelist file errors**: These are fatal — the process should exit with an error.
- **Flock timeout**: If the advisory flock on the inventory file cannot be acquired within 10 seconds, log a warning and skip the device. Will be retried on the next poll cycle.

## Library API

### High-level

```rust
/// Main discovery loop. Runs until cancelled.
pub async fn run(config: RunConfig) -> Result<()>;
```

### Low-level functions

```rust
/// Fetch the unknown devices list via ayurl.
/// Uses aycallhome::load_devices_ordered() internally, then collects
/// the values into a Vec (already deduplicated by serial via the IndexMap key).
pub async fn fetch_unknown(url: &str) -> Result<Vec<aycallhome::Device>>;

/// Connect to a device, verify its serial, and extract hardware metadata.
/// Does NOT assign an asset tag or owner — returns raw DeviceMetadata.
/// Returns one DeviceMetadata per stack member (or a single-element Vec
/// for standalone devices).
/// The expected serial is read from `device.serial` internally.
pub async fn discover_device(
    device: &aycallhome::Device,
    username: &str,
    password: &str,
) -> Result<Vec<DeviceMetadata>>;

/// Idempotent registration: under flock (with 10-second timeout), checks
/// if serial exists in inventory; if not, generates next Sxxxx tag and
/// appends the record. Returns the AssetRecord (existing or newly created).
/// Uses spawn_blocking internally to avoid blocking the async runtime
/// during the flock wait (up to 10s) and file I/O.
pub async fn ensure_registered(
    inventory_path: &Path,
    metadata: &DeviceMetadata,
    owner: &str,
) -> Result<AssetRecord>;

/// Add a serial number to the whitelist file if not already present.
/// Reads the file first to check for duplicates, then appends via O_APPEND if needed.
/// No flock needed — for serials that ayciam appends, ayciam is the sole appender.
/// Other serial numbers in the file may be owned by other inventory tools.
/// TOCTOU race with concurrent non-ayciam writers is accepted — duplicate
/// lines are tolerable (consumers parse into a set).
/// Sync — no flock wait, just a quick file read + conditional append;
/// cheap enough to call directly from async context without spawn_blocking.
pub fn register_serial(serial_file: &Path, serial: &str) -> Result<()>;

/// Seed the whitelist file with all serial numbers from the inventory.
/// Called at startup if the whitelist file does not exist.
/// Malformed JSONL lines are skipped with a warning.
pub fn seed_whitelist(inventory_path: &Path, serial_file: &Path) -> Result<()>;

/// Normalize a MAC address to uppercase with no delimiters.
pub fn normalize_mac(mac: &str) -> String;

/// Look up assets by asset tag, MAC, serial, or radio MAC.
/// Input MACs are normalized before searching.
/// Returns cloned AssetRecord values.
impl AssetCache {
    pub fn new(inventory_path: PathBuf) -> Result<Self>;
    pub fn invalidate(&self);
    pub fn lookup_by_asset_tag(&self, tag: &str) -> Vec<AssetRecord>;
    pub fn lookup_by_mac(&self, mac: &str) -> Vec<AssetRecord>;
    pub fn lookup_by_serial(&self, serial: &str) -> Vec<AssetRecord>;
    pub fn lookup_by_radio_mac(&self, mac: &str) -> Vec<AssetRecord>;
}
```

## File Formats

### JSONL Inventory File

One JSON object per line. Shared across multiple processes/tools — different asset tag prefixes coexist. ayciam owns the `Sxxxx` prefix.

```json
{"asset_tag":"S0001","vendor":"cisco","flavor":"ios","mac_addresses":["AABBCCDDEEFF"],"radio_mac_addresses":[],"sku":"C9300-48P","serial_number":"FCW2345G0AB","platform":"C9300-48P","owner":"Default owner","registered_at":"2026-04-02T14:30:00Z","modules":[{"sku":"C9300-NM-8X","serial_number":"FCW2345G0CD","mac_address":null}]}
```

### Serial Whitelist File

Plain text, one serial per line. Compatible with aycallhome's whitelist format (supports `# comments` and blank lines, though ayciam only appends bare serials).

```
FCW2345G0AB
FCW2345G0CD
```

## Development Process

Development follows **red-green TDD** using a two-agent workflow:

1. **Sonnet agent** implements code using strict red-green TDD:
   - Write a failing test (red).
   - Write the minimal code to make the test pass (green).
   - Refactor if needed (ensure tests still pass).
   - Commit when tests pass.

2. **Opus agent** reviews each commit:
   - Code review for correctness, style, and spec compliance.
   - If changes are requested, Sonnet agent applies them and re-runs tests.
   - When review passes and tests pass, commit the final changes.

This cycle repeats for each unit of functionality.

## Dependencies

- **aycallhome**: `Device` struct, unknown devices list parsing.
- **aycfggen**: `parse_show_version` and `parse_show_inventory` for parsing IOS command output.
- **ayclic**: SSH/Telnet connections to devices.
- **ayurl**: Fetching the unknown devices list (protocol-agnostic).
