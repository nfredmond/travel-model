//! A brute-force timetable search, written to check the RAPTOR engine.
//!
//! It shares no search code with [`crate::raptor`]: for every round it tries
//! every trip of every allowed pattern, from every stop the rider can board
//! at, to every later stop, with no stop marking, no pattern start positions,
//! no binary search over trips, and no reuse between departure minutes. It
//! returns arrival times only.

use crate::raptor::{PathRule, RaptorParams, Source, UNREACHED};
use crate::timetable::Timetable;
use crate::walk::WalkLink;

/// Earliest ride arrival at every stop with at most k rides:
/// `out[k][flag * n_stops + stop]`, for k from 0 (no ride) to `max_rides`.
/// Arrivals later than `t + max_trip` are not kept.
pub fn brute_force_arrivals(
    tt: &Timetable,
    transfers: &[Vec<WalkLink>],
    rule: &PathRule,
    p: &RaptorParams,
    t: i32,
    sources: &[Source],
) -> Vec<Vec<i32>> {
    let ns = tt.stops.len();
    let nf = rule.flags();
    let limit = t.saturating_add(p.max_trip);
    // Where the rider can be (after a ride or a walk), at most k rides.
    let mut at = vec![UNREACHED; nf * ns];
    for s in sources {
        if s.time <= limit {
            let i = s.stop as usize;
            at[i] = at[i].min(s.time);
        }
    }
    let mut rides = vec![vec![UNREACHED; nf * ns]];
    for _k in 1..=p.max_rides {
        let mut ride = rides.last().expect("round 0").clone();
        for (pi, pat) in tt.patterns.iter().enumerate() {
            if !rule.allowed[pi] {
                continue;
            }
            for f_in in 0..nf {
                let f_out = if rule.need_key && rule.key[pi] {
                    1
                } else {
                    f_in
                };
                for j in 0..pat.trips.len() {
                    for i in 0..pat.n_stops() {
                        if !pat.board[i] {
                            continue;
                        }
                        let ready = at[f_in * ns + pat.stops[i] as usize];
                        if ready == UNREACHED || ready + p.min_board_wait > pat.dep(j, i) {
                            continue;
                        }
                        for a in i + 1..pat.n_stops() {
                            let arr = pat.arr(j, a);
                            if pat.alight[a] && arr <= limit {
                                let o = f_out * ns + pat.stops[a] as usize;
                                ride[o] = ride[o].min(arr);
                            }
                        }
                    }
                }
            }
        }
        let mut next = at.clone();
        for f in 0..nf {
            for s in 0..ns {
                let r = ride[f * ns + s];
                if r == UNREACHED {
                    continue;
                }
                next[f * ns + s] = next[f * ns + s].min(r);
                for w in &transfers[s] {
                    let arr = r + w.seconds as i32;
                    if arr <= limit {
                        let o = f * ns + w.stop as usize;
                        next[o] = next[o].min(arr);
                    }
                }
            }
        }
        at = next;
        rides.push(ride);
    }
    rides
}
