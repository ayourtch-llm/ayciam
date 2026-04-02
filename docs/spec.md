# aycscam — Automatic Asset Discovery Specification

## Overview

aycscam is a library and thin wrapper binary that performs automatic asset discovery for Cisco IOS devices. It polls the aycallhome unknown devices list, connects to each unknown device, extracts hardware metadata, assigns an asset tag, and registers the device in a shared JSONL inventory file and the aycallhome serial whitelist.

## Architecture

- **Library crate** (`lib.rs`): Exposes an async `run()` main loop and fine-grained low-level functions.
- **Binary crate** (`main.rs`): Thin CLI wrapper that parses arguments, sets up the runtime, and calls `run()`.

## Data Structures

### AssetRecord

```rust
struct AssetRecord {
    asset_tag: String,
    mac_addresses: Vec<String>,       // Normalized: uppercase, no delimiters
    radio_mac_addresses: Vec<String>,  // Normalized; empty for now
    sku: String,                       // Chassis PID
    serial_number: String,
    owner: String,
    modules: Vec<ModuleRecord>,
}
```

### ModuleRecord

```rust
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
- On any lookup, check file mtime. If mtime > last check + 1 second, reload and rebuild indexes.
- All MAC lookups normalize input (strip delimiters, uppercase) before searching.
- No `&mut self` in any public method signature — safe for parallel use.

## MAC Address Normalization

All MAC addresses are normalized to **uppercase with no delimiters** (e.g., `AABBCCDDEEFF`).

Input may contain colons (`:`), dashes (`-`), dots (`.`), and mixed case. All delimiters are stripped and the result is uppercased.

Applies to: base MACs, radio MACs, module MACs, and lookup queries.

## CLI Interface

```
aycscam [OPTIONS]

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

## Main Loop (`run()`)

The async `run()` function executes the following loop:

1. **Poll** the unknown devices list from `--unknown-url` via ayurl.
2. **For each unknown device** (processed sequentially):
   a. **Check inventory**: Look up the device's serial number in the JSONL inventory file (via AssetCache). If already present, skip to step (e) — just write the serial to the whitelist.
   b. **Resolve IP**: Get the device's IP address from the unknown devices list (prefer IPv6, fall back to IPv4).
   c. **Connect**: Use ayclic to connect to the device. Connection priority:
      1. IPv6 SSH (port 22)
      2. IPv6 Telnet (port 23)
      3. IPv4 SSH (port 22)
      4. IPv4 Telnet (port 23)

      If all connection attempts fail, log a warning and skip to the next device.
   d. **Verify serial**: Run `show version`, parse the serial number. If it does not match the expected serial from the unknown devices list, log a warning, disconnect, and skip to the next device.
   e. **Extract metadata**:
      - From `show version`: base MAC address ("Base ethernet MAC Address" line), serial number, platform.
      - From `show inventory`: chassis PID (SKU), module PIDs, module serials, module MACs (if available).
      - Radio MAC addresses: leave empty for now.
      - Base MAC extraction is designed so per-SKU overrides can be introduced later.
   f. **Generate asset tag**: Read the JSONL inventory file, find all asset tags matching `S<digits>`, take the maximum number, increment by 1. Zero-pad to minimum 4 digits (S0001 .. S9999, then S10000, S10001, ...). If no `Sxxxx` tags exist, start at S0001.
   g. **Write asset record**: Open the JSONL inventory file with `O_APPEND` and write the new `AssetRecord` as a single JSON line.
   h. **Write serial to whitelist**: Open the serial whitelist file with `O_APPEND` and write the serial number on its own line (matching aycallhome's plain-text whitelist format: one serial per line).
3. **Sleep** for `--poll-interval` seconds.
4. **Repeat** from step 1.

## Error Handling

- **Device unreachable**: Log warning, skip, move to next device. Will be retried on the next poll cycle.
- **Serial mismatch**: Log warning, disconnect, skip. Will be retried on the next poll cycle.
- **Any other per-device error**: Log, skip, continue with next device.
- **Inventory file or whitelist file errors**: These are fatal — the process should exit with an error.

## Library API

### High-level

```rust
/// Main discovery loop. Runs until cancelled.
pub async fn run(config: RunConfig) -> Result<()>;
```

### Low-level functions

```rust
/// Fetch the unknown devices list via ayurl.
pub async fn fetch_unknown(url: &str) -> Result<Vec<aycallhome::Device>>;

/// Connect to a device, verify its serial, and extract metadata.
pub async fn discover_device(
    device: &aycallhome::Device,
    expected_serial: &str,
    username: &str,
    password: &str,
) -> Result<AssetRecord>;

/// Generate the next Sxxxx asset tag from the inventory file.
pub fn next_asset_tag(inventory_path: &Path) -> Result<String>;

/// Write an asset record to the JSONL inventory file (O_APPEND).
pub fn register_asset(inventory_path: &Path, record: &AssetRecord) -> Result<()>;

/// Append a serial number to the whitelist file (O_APPEND).
pub fn register_serial(serial_file: &Path, serial: &str) -> Result<()>;

/// Normalize a MAC address to uppercase with no delimiters.
pub fn normalize_mac(mac: &str) -> String;

/// Look up assets by asset tag, MAC, serial, or radio MAC.
/// Input MACs are normalized before searching.
impl AssetCache {
    pub fn new(inventory_path: PathBuf) -> Self;
    pub fn lookup_by_asset_tag(&self, tag: &str) -> Vec<AssetRecord>;
    pub fn lookup_by_mac(&self, mac: &str) -> Vec<AssetRecord>;
    pub fn lookup_by_serial(&self, serial: &str) -> Vec<AssetRecord>;
    pub fn lookup_by_radio_mac(&self, mac: &str) -> Vec<AssetRecord>;
}
```

## File Formats

### JSONL Inventory File

One JSON object per line. Shared across multiple processes/tools — different asset tag prefixes coexist. aycscam owns the `Sxxxx` prefix.

```json
{"asset_tag":"S0001","mac_addresses":["AABBCCDDEEFF"],"radio_mac_addresses":[],"sku":"C9300-48P","serial_number":"FCW2345G0AB","owner":"Default owner","modules":[{"sku":"C9300-NM-8X","serial_number":"FCW2345G0CD","mac_address":null}]}
```

### Serial Whitelist File

Plain text, one serial per line. Compatible with aycallhome's whitelist format (supports `# comments` and blank lines, though aycscam only appends bare serials).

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
- **ayclic**: SSH/Telnet connections to devices.
- **ayurl**: Fetching the unknown devices list (protocol-agnostic).
- **aycfggen** (optional): Reuse `show version` / `show inventory` parsers if suitable, or implement locally.
