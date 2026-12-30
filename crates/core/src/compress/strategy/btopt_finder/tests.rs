use super::*;
use crate::common::REP_START;
use crate::compress::params::MinMatch::MinMatch5;
use crate::compress::parity_fixtures::fill_deterministic;
use crate::parameters::Strategy;

/// Block size used by the W17 fixture (128 KiB).
const BLOCK_BYTES: usize = 131_072;

const FIXTURE: &str = include_str!(concat!(
    env!("CARGO_MANIFEST_DIR"),
    "/../../tests/data/btopt/btopt-w17.txt"
));

struct ExpectedBlock {
    pos: usize,
    ll0: u32,
    rep: RepStartType,
    length_to_beat: u32,
    matches: Vec<(u32, u32)>,
    next_to_update: u32,
}

const fn fixture_params() -> CParams {
    CParams::new(17, 15, 16, 2, MinMatch5, 0, Strategy::BtOpt)
}

fn parse_fixture() -> Vec<ExpectedBlock> {
    let mut blocks = Vec::new();
    let mut current: Option<ExpectedBlock> = None;
    for raw in FIXTURE.lines() {
        let line = raw.trim();
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        if let Some(rest) = line.strip_prefix("pos=") {
            if let Some(prev) = current.take() {
                blocks.push(prev);
            }
            current = Some(ExpectedBlock {
                pos: rest.parse().expect("fixture pos parses"),
                ll0: 0,
                rep: REP_START,
                length_to_beat: 4,
                matches: Vec::new(),
                next_to_update: 0,
            });
            continue;
        }
        let Some(ref mut blk) = current.as_mut() else {
            continue;
        };
        if let Some(rest) = line.strip_prefix("ll0=") {
            blk.ll0 = rest.parse().expect("fixture ll0 parses");
        } else if let Some(rest) = line.strip_prefix("rep=") {
            let parts: Vec<&str> = rest.split(',').collect();
            assert_eq!(parts.len(), 3, "fixture rep has 3 values");
            for (i, parts_i) in parts.into_iter().enumerate() {
                blk.rep[i] = parts_i.parse().expect("fixture rep value parses");
            }
        } else if let Some(rest) = line.strip_prefix("len=") {
            blk.length_to_beat = rest.parse().expect("fixture lengthToBeat parses");
        } else if let Some(rest) = line.strip_prefix("match off=") {
            let mut parts = rest.split(" len=");
            let off: u32 = parts
                .next()
                .expect("fixture match off")
                .parse()
                .expect("parse");
            let len: u32 = parts
                .next()
                .expect("fixture match len")
                .parse()
                .expect("parse");
            blk.matches.push((off, len));
        } else if let Some(rest) = line.strip_prefix("nextToUpdate_after=") {
            blk.next_to_update = rest.parse().expect("fixture nextToUpdate parses");
        }
    }
    if let Some(last) = current.take() {
        blocks.push(last);
    }
    blocks
}

#[test]
fn btopt_finder_matches_c_fixture() {
    let data = fill_deterministic(BLOCK_BYTES);
    let expected = parse_fixture();
    assert!(expected.len() >= 30, "fixture has enough positions");

    let params = fixture_params();
    let mut finder = BtOptFinder::new(&params);
    // minMatch == 5 => mls = BOUNDED(3, 5, 6) = 5
    let mls = MinMatch5;

    for (i, blk) in expected.iter().enumerate() {
        let mut matches = Vec::new();
        let mut ctx = MatchSearchCtx::new(MatchSearchInput {
            data: &data,
            ip_idx: blk.pos,
            i_limit: BLOCK_BYTES,
            rep: blk.rep,
            ll0: blk.ll0,
            length_to_beat: blk.length_to_beat,
            mls,
            matches: &mut matches,
            prefix_len: 0,
        })
        .expect("MatchSearchCtx::new");
        finder.get_all_matches(&mut ctx).expect("get_all_matches");
        assert_eq!(
            matches.len(),
            blk.matches.len(),
            "pos={} match count",
            blk.pos
        );
        for (j, m) in matches.iter().enumerate() {
            let (e_off, e_len) = blk.matches[j];
            assert_eq!(m.off, e_off, "pos={} match {} off", blk.pos, j);
            assert_eq!(m.len, e_len, "pos={} match {} len", blk.pos, j);
        }
        assert_eq!(
            finder.next_to_update_data_relative(),
            blk.next_to_update,
            "pos={} next_to_update (step {})",
            blk.pos,
            i
        );
    }
}
