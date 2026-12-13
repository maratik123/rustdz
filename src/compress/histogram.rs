//! Literal-symbols histogram (mirrors C `HIST_countFast_wksp`).

pub(crate) fn histogram(symbols: &[u8]) -> [u32; 256] {
    let mut counts = [0u32; 256];
    for &s in symbols {
        counts[usize::from(s)] += 1;
    }
    counts
}
