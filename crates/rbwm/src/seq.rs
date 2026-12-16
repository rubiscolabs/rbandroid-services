//! `android.util.SequenceUtils`: sequence numbers used to keep client/server info in order.

/// `SequenceUtils.getInitSeq()`.
pub const INIT_SEQ: i32 = i32::MIN;

/// `SequenceUtils.getNextSeq`: increments, skipping `INIT_SEQ` on wrap.
pub fn next_seq(seq: i32) -> i32 {
    if seq == i32::MAX { INIT_SEQ + 1 } else { seq + 1 }
}

/// `SequenceUtils.isIncomingSeqStale`.
pub fn is_incoming_seq_stale(cur: i32, incoming: i32) -> bool {
    if cur == INIT_SEQ {
        return false;
    }
    let diff = incoming as i64 - cur as i64;
    (diff < 0 && diff > i32::MIN as i64) || diff > i32::MAX as i64
}
