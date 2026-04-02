# ayciam -- Automatic Cisco IOS Asset Manager

ayciam performs automatic asset discovery for Cisco IOS devices. It polls the [aycallhome](../aycallhome) unknown devices list, connects to each unknown device via SSH or Telnet, extracts hardware metadata, assigns an asset tag, and registers the device in a shared JSONL inventory file and the aycallhome serial whitelist.

## Features

- **Automatic polling**: continuously monitors the aycallhome unknown devices list and registers new devices as they appear
- **Stack support**: discovers individual members in Cisco switch stacks, creating separate inventory records per member
- **Idempotent registration**: safe to run multiple instances; uses advisory flock and serial-based dedup
- **Shared inventory**: JSONL inventory file supports multiple tools with different asset tag prefixes (ayciam owns the `S` prefix)
- **One-shot mode**: `--add-device` flag for manually triggering discovery of a single device by IP

## Architecture

- **Library crate** (`lib.rs`): async `run()` main loop plus fine-grained functions (`fetch_unknown`, `discover_device`, `ensure_registered`, `register_serial`, etc.)
- **Binary crate** (`main.rs`): thin CLI wrapper using clap

## Usage

### Loop mode (daemon)

Continuously polls the unknown devices list and registers new devices:

```sh
export IOS_USERNAME=admin
export IOS_PASSWORD=secret

ayciam \
  --unknown-url file:///var/lib/aycallhome/unknown.json \
  --inventory-file /var/lib/ayciam/inventory.jsonl \
  --serial-file /var/lib/ayciam/serials.txt \
  --poll-interval 5 \
  --owner "Network Ops"
```

### Single-device mode

Discover and register a single device by serial and IP, then exit:

```sh
ayciam \
  --add-device FCW2345G0AB 192.168.1.1 \
  --inventory-file /var/lib/ayciam/inventory.jsonl \
  --serial-file /var/lib/ayciam/serials.txt
```

Use `ANY` as the serial number to skip serial verification and register whatever device is found at the address:

```sh
ayciam \
  --add-device ANY 10.0.0.5 \
  --inventory-file inventory.jsonl \
  --serial-file serials.txt
```

### CLI options

| Option | Required | Default | Description |
|--------|----------|---------|-------------|
| `--unknown-url` | Loop mode | -- | ayurl source for aycallhome unknown devices list |
| `--add-device SERIAL IP` | Single mode | -- | Discover one device (use `ANY` to skip serial check) |
| `--inventory-file` | Yes | -- | Path to shared JSONL asset inventory file |
| `--serial-file` | Yes | -- | Path to serial whitelist file |
| `--poll-interval` | No | `5` | Polling interval in seconds (loop mode only) |
| `--owner` | No | `Default owner` | Owner string for new asset records |

Credentials are read from environment variables: `IOS_USERNAME` and `IOS_PASSWORD`.

## Inventory format

The inventory is a JSONL file (one JSON object per line), shared across tools. ayciam uses the `Sxxxx` asset tag prefix:

```json
{"asset_tag":"S0001","vendor":"cisco","flavor":"ios","mac_addresses":["AABBCCDDEEFF"],"radio_mac_addresses":[],"sku":"C9300-48P","serial_number":"FCW2345G0AB","platform":"C9300-48P","owner":"Network Ops","registered_at":"2026-04-02T14:30:00Z","modules":[{"sku":"C9300-NM-8X","serial_number":"FCW2345G0CD","mac_address":null}]}
```

Key fields:
- **asset_tag**: auto-generated `S`-prefixed tag (S0001, S0002, ...)
- **vendor** / **flavor**: always `"cisco"` / `"ios"` for this tool
- **mac_addresses**: normalized MACs (uppercase, no delimiters)
- **sku**: chassis PID from `show inventory`
- **platform**: model number from `show version` (advisory field)
- **modules**: line cards, power supplies, etc. from `show inventory`
- **registered_at**: ISO 8601 UTC timestamp

## Discovery process

For each unknown device:

1. **Connect**: try IPv6 SSH, IPv6 Telnet, IPv4 SSH, IPv4 Telnet (10s timeout per attempt)
2. **Run `show version`**: extract serial, platform, base MAC, and stack member table (30s timeout)
3. **Verify serial**: confirm the device serial matches expectations (or skip with `ANY`)
4. **Run `show inventory`**: extract chassis PID, module PIDs and serials (30s timeout)
5. **Build metadata**: for standalone devices, one record; for stacks, one record per member
6. **Register**: under advisory flock, check for duplicates, assign next `S`-prefixed tag, append to JSONL
7. **Whitelist**: append serial to the whitelist file so aycallhome marks the device as known

## Library API

The library exposes all building blocks for integration into other tools:

```rust
// Main loop
pub async fn run(config: RunConfig) -> Result<()>;

// One-shot discovery
pub async fn run_single_device(serial, ip, inventory_path, serial_file, owner, username, password) -> Result<Vec<AssetRecord>>;

// Individual operations
pub async fn fetch_unknown(url: &str) -> Result<Vec<aycallhome::Device>>;
pub async fn discover_device(device, username, password) -> Result<Vec<DeviceMetadata>>;
pub async fn ensure_registered(inventory_path, metadata, owner) -> Result<AssetRecord>;
pub fn register_serial(serial_file, serial) -> Result<()>;
pub fn seed_whitelist(inventory_path, serial_file) -> Result<()>;

// Parsing helpers
pub fn normalize_mac(mac: &str) -> String;
pub fn parse_base_mac(show_version_output: &str) -> Option<String>;
pub fn parse_switch_table(show_version_output: &str) -> Vec<SwitchTableEntry>;
pub fn build_metadata(show_version, show_inventory, expected_serial) -> Result<Vec<DeviceMetadata>>;

// Cache for inventory lookups
pub struct AssetCache { /* interior-mutable, mtime-based auto-reload */ }
impl AssetCache {
    pub fn new(inventory_path: PathBuf) -> Result<Self>;
    pub fn invalidate(&self);
    pub fn lookup_by_asset_tag(&self, tag: &str) -> Vec<AssetRecord>;
    pub fn lookup_by_mac(&self, mac: &str) -> Vec<AssetRecord>;
    pub fn lookup_by_serial(&self, serial: &str) -> Vec<AssetRecord>;
    pub fn lookup_by_radio_mac(&self, mac: &str) -> Vec<AssetRecord>;
}
```

## Dependencies

| Crate | Role |
|-------|------|
| [aycallhome](../aycallhome) | `Device` struct, unknown devices list parsing |
| [aycfggen](../aycfggen) | `parse_show_version` and `parse_show_inventory` |
| [ayclic](../ayclic) | SSH/Telnet connections to Cisco IOS devices |
| [ayurl](../ayurl) | Protocol-agnostic data fetching |

## Testing

```sh
cargo test          # 69 unit tests
cargo tarpaulin     # ~74% coverage (network code excluded)
```

## Deployment notes

- The **serial whitelist file** should be the same file that aycallhome reads via its `--serial-url` (typically a `file://` URL). This ensures newly registered serials take effect on aycallhome's next whitelist refresh.
- The **inventory file** must be on a local or flock-compatible filesystem. Advisory flock is not reliable on all NFS implementations.
- Multiple ayciam instances can safely share the same inventory file (flock-based mutual exclusion with 10s timeout).

## Specification

The full implementable specification is in [docs/spec.md](docs/spec.md).
