//! Range RAPTOR over a [`Timetable`].
//!
//! RAPTOR (Delling, Pajor, and Werneck, "Round-Based Public Transit
//! Routing," 2012) finds, round by round, the earliest arrival at every stop
//! using at most one, two, three, ... rides. The range extension runs the
//! departure minutes from latest to earliest and keeps each minute's labels
//! as upper bounds for the next, as Conveyal R5's `FastRaptorWorker` does.
//! This is new code written from the published method; no R5 code is
//! copied.
//!
//! Labels carry the path's components (initial wait, ride time, transfer
//! wait, transfer walk, boardings, fare) so a skim never has to rebuild a
//! path. To make a path qualify for a class, the search keeps two copies of
//! every stop: before and after riding a route of the class's own mode
//! ("key" mode, in MTC's terms).
//!
//! Ties: among paths that reach a stop at the same time, [`better`] keeps
//! the one with the shortest walk from the zone, then the most in-vehicle
//! time, the least transfer walking, the fewest rides, the latest first
//! boarding, the most time on the class's own mode, and the lowest fare.
//! The walk from the zone comes first because the model charges it from the
//! zone's distance to its nearest stop, not from the path: a rider is taken
//! to wait at the nearest stop a trip serves, not to walk up the line to
//! board the same vehicle sooner. After that, with arrival fixed, more time
//! riding means less time walking and waiting, which MTC Travel Model One's
//! path builder weighs at twice in-vehicle time (TransitSkims.job: walk
//! links `modefac` 2.0, `iwaitfac` and `xwaitfac` 2.0). These rules choose
//! between labels that meet at a stop. They do not make the result a global
//! optimum: a path that reaches
//! a transfer stop later but rides as long can only survive in a range
//! search, carried from a later departure minute. The skims are therefore
//! defined by the range search over the period's minutes, latest first, as
//! in R5, and [`crate::skims::TransitSkimmer::itinerary`] repeats that sweep.
//! Arrival times do not depend on any of this.
//!
//! Each label carries its rides, so a path can be rebuilt in range mode.

use serde::{Deserialize, Serialize};

use crate::classes::PathClass;
use crate::fares::{FareState, FareSystem, RideLeg};
use crate::timetable::Timetable;
use crate::walk::WalkLink;

/// Arrival time of a stop not reached.
pub const UNREACHED: i32 = i32::MAX;

/// What a path may ride.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
pub enum PathMode {
    /// One of MTC's five classes: routes of that class and below, with at
    /// least one ride on the class's own mode.
    Class(PathClass),
    /// Any route, no required mode (MTC's generic accessibility path).
    AnyTransit,
}

impl PathMode {
    /// `LOC` ... `COM`, or `TRN`.
    pub fn code(self) -> &'static str {
        match self {
            PathMode::Class(c) => c.code(),
            PathMode::AnyTransit => "TRN",
        }
    }
}

/// Which patterns a mode may ride and which count as its key mode.
#[derive(Clone, Debug, PartialEq)]
pub struct PathRule {
    pub mode: PathMode,
    pub allowed: Vec<bool>,
    pub key: Vec<bool>,
    pub ferry: Vec<bool>,
    /// The path must ride a key pattern (every class except local bus).
    pub need_key: bool,
}

impl PathRule {
    pub fn new(tt: &Timetable, mode: PathMode) -> Self {
        let cls = |p: &crate::timetable::Pattern| tt.routes[p.route as usize].class;
        let (allowed, key): (Vec<bool>, Vec<bool>) = tt
            .patterns
            .iter()
            .map(|p| match mode {
                PathMode::AnyTransit => (true, false),
                PathMode::Class(c) => (c.may_use(cls(p)), cls(p) == c),
            })
            .unzip();
        let ferry = tt
            .patterns
            .iter()
            .map(|p| tt.routes[p.route as usize].ferry)
            .collect();
        let need_key = matches!(mode, PathMode::Class(c) if c != PathClass::Loc);
        PathRule {
            mode,
            allowed,
            key,
            ferry,
            need_key,
        }
    }

    /// Number of stop copies: 2 when a key ride is required.
    pub fn flags(&self) -> usize {
        if self.need_key { 2 } else { 1 }
    }

    /// The copy a finished path must reach.
    pub fn target_flag(&self) -> usize {
        self.flags() - 1
    }
}

/// Search settings.
#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
pub struct RaptorParams {
    /// Most rides (boardings) in a path.
    pub max_rides: usize,
    /// A vehicle must leave at least this many seconds after the rider
    /// reaches the stop.
    pub min_board_wait: i32,
    /// Longest trip, departure from the zone to arrival at the last stop,
    /// in seconds.
    pub max_trip: i32,
}

/// 60 seconds: R5's `MINIMUM_BOARD_WAIT_SEC` ("a vehicle must depart at
/// least this long after the rider arrives at the stop").
pub const DEFAULT_MIN_BOARD_WAIT_S: i32 = 60;

/// 120 minutes: R5's default `maxTripDurationMinutes`.
pub const DEFAULT_MAX_TRIP_S: i32 = 7_200;

/// 5 rides (4 transfers). MTC Travel Model One's path builder has no hard
/// limit: its comment says it means to "discourage more than four transfers
/// with a 60 minute penalty", and its values for walk access (`factor
/// boardpen = 0, 20, 45, 50, 60`, TransitSkims.job) add 20, 45, 50, and 60
/// perceived minutes at the second through fifth boarding, so the 60 falls
/// on the fourth transfer. This router allows that fifth ride and stops
/// there. Its own charge per transfer is
/// [`crate::skims::DEFAULT_TRANSFER_PENALTY_S`], 10 minutes, the weight the
/// donor's mode choice gives a transfer, which is lighter than TM1's path
/// builder; paths here transfer more readily than TM1's.
pub const DEFAULT_MAX_RIDES: usize = 5;

impl Default for RaptorParams {
    fn default() -> Self {
        Self {
            max_rides: DEFAULT_MAX_RIDES,
            min_board_wait: DEFAULT_MIN_BOARD_WAIT_S,
            max_trip: DEFAULT_MAX_TRIP_S,
        }
    }
}

/// Most rides a path may have. R5's default `maxRides` is 8.
pub const MAX_RIDES_LIMIT: usize = 8;

/// One ride of a path.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct RideRef {
    pub pattern: u32,
    pub trip: u32,
    pub board_pos: u16,
    pub alight_pos: u16,
}

impl RideRef {
    const NONE: RideRef = RideRef {
        pattern: u32::MAX,
        trip: 0,
        board_pos: 0,
        alight_pos: 0,
    };
}

/// A path to a stop and what it is made of. Times are seconds.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Label {
    pub arr: i32,
    /// Departure of the first ride.
    pub first_board: i32,
    /// Walk from the zone to the first stop.
    pub access: u32,
    pub ivt: u32,
    /// Ride time on the path class's own mode.
    pub key_ivt: u32,
    pub ferry_ivt: u32,
    /// Waiting at transfer stops.
    pub xwait: u32,
    /// Walking between stops.
    pub waux: u32,
    pub boards: u8,
    pub fare: FareState,
    /// The first `boards` entries are the path's rides, in order.
    pub rides: [RideRef; MAX_RIDES_LIMIT],
}

impl Label {
    pub const EMPTY: Label = Label {
        arr: UNREACHED,
        first_board: UNREACHED,
        access: 0,
        ivt: 0,
        key_ivt: 0,
        ferry_ivt: 0,
        xwait: 0,
        waux: 0,
        boards: 0,
        fare: FareState {
            cents: 0,
            unknown: false,
            ticket: None,
        },
        rides: [RideRef::NONE; MAX_RIDES_LIMIT],
    };

    pub fn reached(&self) -> bool {
        self.arr != UNREACHED
    }
}

/// A place the search starts: a stop, the time the rider is there, and the
/// walk it took from the zone.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Source {
    pub stop: u32,
    pub time: i32,
    pub access: u32,
}

/// Whether label `a` is better than `b`: earlier arrival, then the tie rules
/// in the module notes. Every rule after arrival is kept by any further leg,
/// so a better label at a stop stays better at every later stop.
pub fn better(a: &Label, b: &Label) -> bool {
    let ord = a
        .arr
        .cmp(&b.arr)
        .then(a.access.cmp(&b.access))
        .then(b.ivt.cmp(&a.ivt))
        .then(a.waux.cmp(&b.waux))
        .then(a.boards.cmp(&b.boards))
        .then(b.first_board.cmp(&a.first_board))
        .then(b.key_ivt.cmp(&a.key_ivt))
        .then(a.fare.cents.cmp(&b.fare.cents));
    ord == std::cmp::Ordering::Less
}

/// The label of a rider who boarded trip `j` at position `bpos` from label
/// `b` and is on board at time `t` (fare and ride list not set).
fn ride_on(
    b: &Label,
    pat: &crate::timetable::Pattern,
    j: usize,
    bpos: usize,
    t: i32,
    is_key: bool,
    is_ferry: bool,
) -> Label {
    let dep_b = pat.dep(j, bpos);
    let ride_t = (t - dep_b) as u32;
    let mut l = *b;
    l.arr = t;
    if b.boards == 0 {
        l.first_board = dep_b;
    } else {
        l.xwait += (dep_b - b.arr) as u32;
    }
    l.ivt += ride_t;
    if is_key {
        l.key_ivt += ride_t;
    }
    if is_ferry {
        l.ferry_ivt += ride_t;
    }
    l.boards = b.boards + 1;
    l
}

/// One leg of a rebuilt path.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum PathLeg {
    Access {
        stop: u32,
        seconds: u32,
    },
    Ride {
        pattern: u32,
        trip: u32,
        board_pos: u16,
        alight_pos: u16,
    },
    Walk {
        from: u32,
        to: u32,
        seconds: u32,
    },
}

/// The search state for one origin and one path mode.
pub struct Engine<'a> {
    tt: &'a Timetable,
    transfers: &'a [Vec<WalkLink>],
    fares: &'a FareSystem,
    rule: &'a PathRule,
    p: RaptorParams,
    nf: usize,
    ns: usize,
    np: usize,
    /// Best arrival by a ride, with at most k rides: [k][flag][stop].
    ride: Vec<Label>,
    /// Best arrival by a ride or a walk after it: [k][flag][stop].
    best: Vec<Label>,
    marked: Vec<bool>,
    marked_list: Vec<(u8, u32)>,
    pattern_from: Vec<u32>,
    pattern_list: Vec<(u8, u32)>,
    ride_improved: Vec<bool>,
    ride_improved_list: Vec<(u8, u32)>,
    /// Stops whose ride label (either copy) changed in the last run.
    target_changed: Vec<bool>,
    target_changed_list: Vec<u32>,
}

impl<'a> Engine<'a> {
    pub fn new(
        tt: &'a Timetable,
        transfers: &'a [Vec<WalkLink>],
        fares: &'a FareSystem,
        rule: &'a PathRule,
        p: RaptorParams,
    ) -> Self {
        let (nf, ns, np) = (rule.flags(), tt.stops.len(), tt.patterns.len());
        let n = (p.max_rides + 1) * nf * ns;
        Engine {
            tt,
            transfers,
            fares,
            rule,
            p,
            nf,
            ns,
            np,
            ride: vec![Label::EMPTY; n],
            best: vec![Label::EMPTY; n],
            marked: vec![false; nf * ns],
            marked_list: Vec::new(),
            pattern_from: vec![u32::MAX; nf * np],
            pattern_list: Vec::new(),
            ride_improved: vec![false; nf * ns],
            ride_improved_list: Vec::new(),
            target_changed: vec![false; ns],
            target_changed_list: Vec::new(),
        }
    }

    pub fn params(&self) -> &RaptorParams {
        &self.p
    }

    pub fn rule(&self) -> &PathRule {
        self.rule
    }

    #[inline]
    fn idx(&self, k: usize, f: usize, s: usize) -> usize {
        (k * self.nf + f) * self.ns + s
    }

    /// Forgets every label (a new origin).
    pub fn reset(&mut self) {
        self.ride.fill(Label::EMPTY);
        self.best.fill(Label::EMPTY);
    }

    /// The best ride arrival at `stop` in copy `flag` with at most `k` rides.
    pub fn ride_label(&self, k: usize, flag: usize, stop: usize) -> &Label {
        &self.ride[self.idx(k, flag, stop)]
    }

    /// The best arrival (ride or walk) at `stop` with at most `k` rides.
    pub fn best_label(&self, k: usize, flag: usize, stop: usize) -> &Label {
        &self.best[self.idx(k, flag, stop)]
    }

    /// Stops whose ride label, in either copy, improved in the last run.
    pub fn changed_stops(&self) -> &[u32] {
        &self.target_changed_list
    }

    /// As [`Engine::changed_stops`] (the name from when only the copy a
    /// finished path must reach was tracked).
    pub fn target_changes(&self) -> &[u32] {
        self.changed_stops()
    }

    /// Stores `l` at round `k` and every later round it improves.
    fn improve(
        v: &mut [Label],
        base: impl Fn(usize) -> usize,
        k: usize,
        kmax: usize,
        l: Label,
    ) -> bool {
        if !better(&l, &v[base(k)]) {
            return false;
        }
        v[base(k)] = l;
        for j in k + 1..=kmax {
            let i = base(j);
            if better(&l, &v[i]) {
                v[i] = l;
            } else {
                break;
            }
        }
        true
    }

    fn mark(&mut self, f: usize, s: usize) {
        let i = f * self.ns + s;
        if !self.marked[i] {
            self.marked[i] = true;
            self.marked_list.push((f as u8, s as u32));
        }
    }

    /// One departure minute: the rider leaves the zone at `t` and is at each
    /// source stop at its `time`. Labels from earlier calls are kept (range
    /// RAPTOR); call [`Engine::reset`] for an independent search.
    pub fn run(&mut self, t: i32, sources: &[Source]) {
        let kmax = self.p.max_rides;
        let limit = t.saturating_add(self.p.max_trip);
        for &s in &self.target_changed_list {
            self.target_changed[s as usize] = false;
        }
        self.target_changed_list.clear();
        for src in sources {
            if src.time > limit {
                continue;
            }
            let l = Label {
                arr: src.time,
                access: src.access,
                ..Label::EMPTY
            };
            let (nf, ns) = (self.nf, self.ns);
            let s = src.stop as usize;
            if Self::improve(&mut self.best, |k| k * nf * ns + s, 0, kmax, l) {
                self.mark(0, s);
            }
        }
        for k in 1..=kmax {
            if self.marked_list.is_empty() {
                break;
            }
            for &(f, s) in &self.marked_list {
                self.marked[f as usize * self.ns + s as usize] = false;
                for &(p, pos) in &self.tt.stop_patterns[s as usize] {
                    if !self.rule.allowed[p as usize] {
                        continue;
                    }
                    let slot = f as usize * self.np + p as usize;
                    if self.pattern_from[slot] == u32::MAX {
                        self.pattern_list.push((f, p));
                        self.pattern_from[slot] = pos;
                    } else if pos < self.pattern_from[slot] {
                        self.pattern_from[slot] = pos;
                    }
                }
            }
            self.marked_list.clear();
            let mut list = std::mem::take(&mut self.pattern_list);
            list.sort_unstable();
            for &(f, p) in &list {
                let slot = f as usize * self.np + p as usize;
                let start = self.pattern_from[slot] as usize;
                self.pattern_from[slot] = u32::MAX;
                self.scan(k, f as usize, p as usize, start, limit);
            }
            list.clear();
            self.pattern_list = list;
            // Walking transfers from stops reached by a ride in this round.
            let mut imp = std::mem::take(&mut self.ride_improved_list);
            imp.sort_unstable();
            let transfers = self.transfers;
            for &(f, s) in &imp {
                let (f, s) = (f as usize, s as usize);
                self.ride_improved[f * self.ns + s] = false;
                let r = self.ride[self.idx(k, f, s)];
                for w in &transfers[s] {
                    let arr = r.arr + w.seconds as i32;
                    let to = w.stop as usize;
                    if arr > limit || arr > self.best[self.idx(k, f, to)].arr {
                        continue;
                    }
                    let l = Label {
                        arr,
                        waux: r.waux + w.seconds,
                        ..r
                    };
                    let (nf, ns) = (self.nf, self.ns);
                    if Self::improve(&mut self.best, |j| (j * nf + f) * ns + to, k, kmax, l) {
                        self.mark(f, to);
                    }
                }
            }
            imp.clear();
            self.ride_improved_list = imp;
        }
        for &(f, s) in &self.marked_list {
            self.marked[f as usize * self.ns + s as usize] = false;
        }
        self.marked_list.clear();
    }

    fn scan(&mut self, k: usize, f_in: usize, p: usize, start: usize, limit: i32) {
        let tt = self.tt;
        let pat = &tt.patterns[p];
        let f_out = if self.rule.need_key && self.rule.key[p] {
            1
        } else {
            f_in
        };
        let (is_key, is_ferry) = (self.rule.key[p], self.rule.ferry[p]);
        let kmax = self.p.max_rides;
        let mut cur: Option<(usize, usize, Label)> = None;
        for pos in start..pat.n_stops() {
            let s = pat.stops[pos] as usize;
            if let Some((j, bpos, b)) = cur
                && pat.alight[pos]
            {
                let arr = pat.arr(j, pos);
                if arr <= limit && arr <= self.ride[self.idx(k, f_out, s)].arr {
                    let mut l = ride_on(&b, pat, j, bpos, arr, is_key, is_ferry);
                    // One fare for the whole ride, by the route boarded,
                    // also where the rider stays seated onto the next trip
                    // of the vehicle's block.
                    let route = &tt.routes[pat.route_at[bpos] as usize];
                    l.fare = self.fares.ride(
                        b.fare,
                        &RideLeg {
                            feed: route.feed,
                            gtfs_route: route.gtfs_route,
                            stops: &pat.stops[bpos..=pos],
                            board_time: pat.dep(j, bpos),
                        },
                    );
                    l.rides[b.boards as usize] = RideRef {
                        pattern: p as u32,
                        trip: j as u32,
                        board_pos: bpos as u16,
                        alight_pos: pos as u16,
                    };
                    let (nf, ns) = (self.nf, self.ns);
                    if Self::improve(&mut self.ride, |j| (j * nf + f_out) * ns + s, k, kmax, l) {
                        let ri = f_out * ns + s;
                        if !self.ride_improved[ri] {
                            self.ride_improved[ri] = true;
                            self.ride_improved_list.push((f_out as u8, s as u32));
                        }
                        if !self.target_changed[s] {
                            self.target_changed[s] = true;
                            self.target_changed_list.push(s as u32);
                        }
                    }
                    if Self::improve(&mut self.best, |j| (j * nf + f_out) * ns + s, k, kmax, l) {
                        self.mark(f_out, s);
                    }
                }
            }
            if pat.board[pos] {
                let b = self.best[self.idx(k - 1, f_in, s)];
                if b.reached()
                    && let Some(j) = pat.first_trip_departing(pos, b.arr + self.p.min_board_wait)
                {
                    let switch = match cur {
                        None => true,
                        Some((cj, _, _)) if j < cj => true,
                        Some((cj, cpos, cb)) if j == cj => {
                            // The same trip boarded here instead: compare the
                            // two riders as the vehicle leaves this stop.
                            let dep = pat.dep(j, pos);
                            let stay = ride_on(&cb, pat, j, cpos, dep, is_key, is_ferry);
                            let here = ride_on(&b, pat, j, pos, dep, is_key, is_ferry);
                            better(&here, &stay)
                        }
                        Some(_) => false,
                    };
                    if switch {
                        cur = Some((j, pos, b));
                    }
                }
            }
        }
    }

    /// Rebuilds the path of the ride label at (`k`, `flag`, `stop`), first
    /// leg first.
    pub fn path(&self, k: usize, flag: usize, stop: usize) -> Vec<PathLeg> {
        self.path_of(&self.ride[self.idx(k, flag, stop)])
    }

    /// Rebuilds the path a label describes, first leg first. A label kept
    /// from an earlier run can be passed even after the engine's own label
    /// at that stop has changed.
    pub fn path_of(&self, l: &Label) -> Vec<PathLeg> {
        let mut legs = Vec::new();
        let mut prev: Option<u32> = None;
        for r in &l.rides[..l.boards as usize] {
            let pat = &self.tt.patterns[r.pattern as usize];
            let board = pat.stops[r.board_pos as usize];
            match prev {
                None => legs.push(PathLeg::Access {
                    stop: board,
                    seconds: l.access,
                }),
                Some(from) if from != board => {
                    let seconds = self.transfers[from as usize]
                        .iter()
                        .find(|w| w.stop == board)
                        .map_or(0, |w| w.seconds);
                    legs.push(PathLeg::Walk {
                        from,
                        to: board,
                        seconds,
                    });
                }
                Some(_) => {}
            }
            legs.push(PathLeg::Ride {
                pattern: r.pattern,
                trip: r.trip,
                board_pos: r.board_pos,
                alight_pos: r.alight_pos,
            });
            prev = Some(pat.stops[r.alight_pos as usize]);
        }
        legs
    }
}
