use super::table::normalize_m2;

fn norm(
    counts: &[u32],
    table_log: u8,
    max: usize,
    low_prob_count: i16,
) -> Result<Vec<i16>, crate::error::Error> {
    let total: u32 = counts.iter().sum();
    let mut normalized = vec![0i16; max + 1];
    normalize_m2(
        &mut normalized,
        table_log,
        counts,
        total,
        max,
        low_prob_count,
    )?;
    Ok(normalized)
}

#[test]
fn zero_count_symbols_stay_zero() {
    // counts[0] == 0 → normalized[0] = 0, rest computed.
    let n = norm(&[0, 5], 3, 1, 1).unwrap();
    assert_eq!(n[0], 0);
    assert!(n[1] >= 1);
}

#[test]
fn low_threshold_symbols_get_low_prob_count() {
    // table_log=1, total=4 → low_threshold=2, low_one=3.
    // counts[0]=1 <= threshold → low_prob; counts[1]=3 <= low_one → 1.
    // to_distribute = 2-2 = 0 → early return.
    let n = norm(&[1, 3], 1, 1, 7).unwrap();
    assert_eq!(n[0], 7);
    assert_eq!(n[1], 1);
}

#[test]
fn normal_path_assigns_weights_to_remaining_symbols() {
    let n = norm(&[1, 3], 3, 1, 1).unwrap();
    assert!(n[0] >= 1);
    assert!(n[1] >= 1);
}

#[test]
fn all_symbols_poor_gives_remaining_to_max() {
    // table_log=2, total=12, low_threshold=3, low_one=4.
    // counts[0]=counts[1]=counts[2]=4: > threshold but <= low_one → all get 1.
    // distributed=3 == max+1, to_distribute=4-3=1 → all-poor branch.
    // max symbol (0) accumulates to_distribute.
    let n = norm(&[4, 4, 4], 2, 2, 3).unwrap();
    assert_eq!(n[0], 1 + 1);
    assert_eq!(n[1], 1);
    assert_eq!(n[2], 1);
}

#[test]
fn renormalize_branch_reassigns_symbols_below_new_threshold() {
    // table_log=1, total=34, low_threshold=17, low_one=25.
    // counts[0]=30: not low_prob (>17), not <= low_one (>25) → NOT_YET.
    // counts[1]=4 <= threshold → low_prob. distributed=1, total=30, to_distribute=1.
    // total/to_distribute (30) > low_one (25) → renormalize fires.
    // low_one = 90/(1*2)=45; counts[0]=30 <= 45 → normalized[0]=1, total=0.
    // distributed=2 = max+1 → all-poor branch: max(0) gets to_distribute(0).
    let n = norm(&[30, 4], 1, 1, 2).unwrap();
    assert_eq!(n[1], 2);
    assert!(n[0] >= 1);
}

#[test]
fn non_not_yet_assigned_counts_are_skipped() {
    // Ensure a zero-count symbol with normalized explicitly 0 is skipped in the final loop.
    let n = norm(&[0, 1, 3], 2, 2, 1).unwrap();
    assert_eq!(n[0], 0);
    assert!(n[1] >= 1);
    assert!(n[2] >= 1);
}
