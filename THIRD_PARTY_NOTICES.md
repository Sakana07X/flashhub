# Third-Party Notices and Algorithm Attributions

FlashHub is licensed under the GNU Affero General Public License v3.0 only (`AGPL-3.0-only`).

The native WeChat 4.2.x read-only incremental collector (`crates/collector-wx`) is implemented in pure Rust from scratch using documented SQLite / SQLCipher 4 / Zstandard specifications and public algorithm/format conclusions from the following open-source projects. **No proprietary third-party binaries or Tencent client binaries are bundled, modified, injected, or redistributed by FlashHub.**

---

## Referenced Open-Source Projects

### 1. ChatFolio
- **License**: Mozilla Public License 2.0 (`MPL-2.0`)
- **Compatibility**: Per MPL-2.0 §3.3, works derived from MPL-2.0-licensed algorithm/structure references may be distributed as part of a Larger Work under `AGPL-3.0-only`.
- **Referenced Concepts**:
  - WCDB / SQLCipher 4 key verification and per-database key caching structure (`(account, rel_path, salt)`).
  - Read-only `Config.Cipher` memory marker scanning pattern and defensive region size bounds.
  - SQLite WAL incremental frame parsing, commit boundary (`dbsize_after_commit != 0`) detection, and cumulative checksum continuity checks.
  - Dynamic `Msg_<md5>` shard table discovery and column-name-based schema normalization.

### 2. yuerhoo
- **License**: Apache License 2.0 (`Apache-2.0`)
- **Compatibility**: Apache-2.0 grants permissive copyright and patent rights compatible with downstream `AGPL-3.0-only` distribution when retaining attribution notices.
- **Referenced Conclusions**:
  - PE executable `.text` section static XOR constant pattern (`4 × mov rdx, imm64` + `test rax, rax`, `48 BA <imm64>` + `48 85 C0`) for WeChat 4.2.x key derivation.
  - Media container V2/V1/XOR header offset conclusions (`aes_size`, offset 15 AES-ECB payload layout) for future phase media support.

### 3. 328336690/wechat-decrypt
- **License**: MIT License (`MIT`)
- **Referenced Concepts**:
  - SQLCipher 4 single-page AES-256-CBC decryption and `SQLite format 3\0` page-1 header restoration.
  - SQLite WAL header/frame binary layout, salt mismatch filtering, and `seek((pgno - 1) * 4096)` page patching semantics.

### 4. freanocank/wechat-decrypt
- **License**: MIT License (`MIT`)
- **Referenced Concepts**:
  - WeChat 4.x `local_type & 0xFFFFFFFF` message type classification (`1`, `3`, `34`, `43`, `49`, `10000`).
  - XML `appmsg` card `<title>` field extraction and group chat `<wxid>:\n` sender prefix convention.

---

## Runtime & Compliance Boundaries

- **Read-Only Local Processing**: `crates/collector-wx` only performs read-only discovery, read-only memory inspection (`PROCESS_VM_READ | PROCESS_QUERY_INFORMATION` on Windows), and read-only SQLite/WAL decryption into a private plaintext work directory.
- **No Binary Redistribution**: FlashHub does not ship, download, patch, or wrap any Tencent executable, DLL, or proprietary messaging protocol binary.
- **In-Memory Key Handling**: Decryption keys remain strictly in volatile process memory and are never persisted to `desktop.json` or emitted in logs.
