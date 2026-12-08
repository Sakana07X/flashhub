//! WAL 增量提交帧提取：识别提交边界、过滤旧 salt 遗留帧、保持 checksum 链连续。

use std::collections::BTreeMap;

use super::parse::{
    WAL_FRAME_TOTAL_SIZE, WAL_HEADER_SIZE, WalHeader, parse_wal_frame, parse_wal_header,
};

/// 持久化 WAL 增量游标状态。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct WalCursorState {
    pub last_frame: u32,
    pub last_csum1: u32,
    pub last_csum2: u32,
    pub salt1: u32,
    pub salt2: u32,
    pub db_mtime_ms: i64,
}

/// 已提交的增量页变更集合（同页号保留最后一次写入）。
#[derive(Debug, Clone)]
pub struct WalDelta {
    pub header: WalHeader,
    pub pages: BTreeMap<u32, Vec<u8>>,
    pub dbsize_after_commit: u32,
    pub last_committed_frame: u32,
    pub last_committed_csum: (u32, u32),
}

#[derive(Debug)]
pub enum WalDeltaOutcome {
    /// 无有效 WAL 头或尚未产生帧（等价空 WAL）。
    Empty,
    /// salt 改变、checksum 断链或无有效增量起点，需要全量重建明文副本。
    NeedsFullRebuild,
    /// 成功提取增量（`pages` 为空表示暂无新提交事务）。
    Delta(WalDelta),
}

/// 从 `cursor` 之后提取所有连续且已完成提交（`dbsize_after_commit != 0`）的帧。
/// 若传入 `cursor == None`，则视为从第 1 帧起全量提取已提交帧。
pub fn extract_wal_delta(wal_bytes: &[u8], cursor: Option<&WalCursorState>) -> WalDeltaOutcome {
    if wal_bytes.len() < WAL_HEADER_SIZE {
        return WalDeltaOutcome::Empty;
    }
    let Ok(header) = parse_wal_header(wal_bytes) else {
        return WalDeltaOutcome::Empty;
    };

    let (start_frame, mut prev_csum) = match cursor {
        Some(c) => {
            if c.salt1 != header.salt1 || c.salt2 != header.salt2 {
                return WalDeltaOutcome::NeedsFullRebuild;
            }
            if c.last_frame == 0 {
                (1u32, (header.csum1, header.csum2))
            } else {
                // 校验前一游标位置确实还对应同一条 WAL 链
                let prev_off =
                    WAL_HEADER_SIZE + ((c.last_frame - 1) as usize) * WAL_FRAME_TOTAL_SIZE;
                let Some(prev_slice) = wal_bytes.get(prev_off..prev_off + WAL_FRAME_TOTAL_SIZE)
                else {
                    return WalDeltaOutcome::NeedsFullRebuild;
                };
                let frame_salt1 = u32::from_be_bytes([
                    prev_slice[8],
                    prev_slice[9],
                    prev_slice[10],
                    prev_slice[11],
                ]);
                let frame_salt2 = u32::from_be_bytes([
                    prev_slice[12],
                    prev_slice[13],
                    prev_slice[14],
                    prev_slice[15],
                ]);
                let frame_csum1 = u32::from_be_bytes([
                    prev_slice[16],
                    prev_slice[17],
                    prev_slice[18],
                    prev_slice[19],
                ]);
                let frame_csum2 = u32::from_be_bytes([
                    prev_slice[20],
                    prev_slice[21],
                    prev_slice[22],
                    prev_slice[23],
                ]);
                if frame_salt1 != header.salt1
                    || frame_salt2 != header.salt2
                    || frame_csum1 != c.last_csum1
                    || frame_csum2 != c.last_csum2
                {
                    return WalDeltaOutcome::NeedsFullRebuild;
                }
                (c.last_frame + 1, (c.last_csum1, c.last_csum2))
            }
        }
        None => (1u32, (header.csum1, header.csum2)),
    };

    let mut frame_idx = start_frame;
    let mut pending_tx: Vec<(u32, Vec<u8>)> = Vec::new();
    let mut committed_pages: BTreeMap<u32, Vec<u8>> = BTreeMap::new();
    let mut committed_dbsize = 0u32;
    let mut last_committed_frame = cursor.map_or(0, |c| c.last_frame);
    let mut last_committed_csum = prev_csum;

    loop {
        let off = WAL_HEADER_SIZE + ((frame_idx - 1) as usize) * WAL_FRAME_TOTAL_SIZE;
        if off + WAL_FRAME_TOTAL_SIZE > wal_bytes.len() {
            break;
        }
        let Some(frame) = parse_wal_frame(&wal_bytes[off..], frame_idx, &header, prev_csum) else {
            break;
        };
        prev_csum = (frame.csum1, frame.csum2);
        pending_tx.push((frame.pgno, frame.page.to_vec()));

        if frame.dbsize_after_commit != 0 {
            for (pgno, page) in pending_tx.drain(..) {
                committed_pages.insert(pgno, page);
            }
            committed_dbsize = frame.dbsize_after_commit;
            last_committed_frame = frame.frame_index;
            last_committed_csum = prev_csum;
        }

        frame_idx += 1;
    }

    WalDeltaOutcome::Delta(WalDelta {
        header,
        pages: committed_pages,
        dbsize_after_commit: committed_dbsize,
        last_committed_frame,
        last_committed_csum,
    })
}
