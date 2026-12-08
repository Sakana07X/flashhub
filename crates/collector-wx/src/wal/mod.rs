//! SQLite WAL 增量解析、提交边界识别与明文工作副本合并。

pub mod delta;
pub mod merge;
pub mod parse;

pub use delta::{WalCursorState, WalDelta, WalDeltaOutcome, extract_wal_delta};
pub use merge::{SyncDbOutcome, sync_db_to_plaintext};
pub use parse::{
    WAL_FRAME_HEADER_SIZE, WAL_HEADER_SIZE, WAL_MAGIC_BE, WAL_MAGIC_LE, WalFrame, WalHeader,
    parse_wal_frame, parse_wal_header, wal_checksum,
};
