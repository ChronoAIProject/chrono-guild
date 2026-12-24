//! When a replica may say that MongoDB is away, and when one may end runs.
//!
//! A confirmation without MongoDB counts for one numbered list of replicas and needs the word of everyone on it.
//! The property: once a replica may end runs, no confirmation can be given for any list from before it joined.

#[cfg(verus_only)]
use vstd::prelude::*;

/// A replica speaks without MongoDB for so long, from before it asked for the list it last read.
#[cfg_attr(verus_only, verus_verify)]
pub const SPEAKS_S: u64 = 3600;
/// The longest time from the question to Valkey until the answer leaves for the worker.
#[cfg_attr(verus_only, verus_verify)]
pub const ANSWER_S: u64 = 10;
/// A replica that was on the list for longer than this knows that every confirmation from before is over.
#[cfg_attr(verus_only, verus_verify)]
pub const FORGOTTEN_S: u64 = 80 * 60;
/// The longest lease. The contract publishes this number.
#[cfg_attr(verus_only, verus_verify)]
pub const LONGEST_LEASE_S: u64 = 900;
/// Assumed: an answer is with the worker so long after it left. This only matters to a worker that counts its lease
/// from the answer. The contract says that it counts from when it asked.
#[cfg_attr(verus_only, verus_verify)]
pub const ARRIVES_S: u64 = 30;
/// Assumed: over these times, no replica's clock is further from the real time than this. It includes any time in
/// which the machine stood still and its clock did not notice.
#[cfg_attr(verus_only, verus_verify)]
pub const CLOCK_OFF_S: u64 = 120;

#[cfg_attr(verus_only, verus_verify)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Lists {
	/// Of the newest list. It rises with every change.
	pub number: u64,
	/// No confirmation can be given for a list with a lower number.
	pub dead_below: u64,
}

/// Whether a replica may say for this list that MongoDB is away, and ask whether everyone does.
/// It has had no answer from MongoDB for `silent_s`. `since_read_s` counts from before it asked for the list.
#[cfg_attr(verus_only, verus_verify(dual_spec(speaks)))]
#[cfg_attr(verus_only, verus_spec(may =>
	ensures
		may == speaks(list, silent_up_to, silent_s, since_read_s),
		may ==> list > silent_up_to && silent_s >= 11 && since_read_s < SPEAKS_S,
))]
pub fn may_speak(list: u64, silent_up_to: u64, silent_s: u64, since_read_s: u64) -> bool {
	list > silent_up_to && silent_s >= 11 && since_read_s < SPEAKS_S
}

/// Whether a confirmation may still leave for the worker. Ask right before that.
/// Both times are from the same clock, and `since_read_s` is from the read that counted when Valkey was asked.
#[cfg_attr(verus_only, verus_verify(dual_spec(answers)))]
#[cfg_attr(verus_only, verus_spec(may =>
	ensures
		may == answers(since_read_s, since_asked_s),
		may ==> since_read_s < SPEAKS_S + ANSWER_S,
))]
pub fn may_answer(since_read_s: u64, since_asked_s: u64) -> bool {
	since_asked_s < ANSWER_S && since_read_s < SPEAKS_S + ANSWER_S
}

/// A replica that knows of this list never speaks for an older one again.
#[cfg_attr(verus_only, verus_spec(up_to =>
	ensures
		up_to == silent_after(silent_up_to, number),
		up_to >= silent_up_to,
		number > 0 ==> up_to >= number - 1,
))]
pub fn after_read(silent_up_to: u64, number: u64) -> u64 {
	if number > 0 && number - 1 > silent_up_to { number - 1 } else { silent_up_to }
}

/// Whether a replica on the newest list may end runs. `since` is the first list that it is on, and `waited_s` counts
/// from when it knew that a majority of MongoDB had that list.
#[cfg_attr(verus_only, verus_verify(dual_spec(ends)))]
#[cfg_attr(verus_only, verus_spec(may =>
	ensures may == ends(dead_below, since, waited_s),
))]
pub fn may_end(dead_below: u64, since: u64, waited_s: Option<u64>) -> bool {
	dead_below >= since
		|| match waited_s {
			Some(waited) => waited > FORGOTTEN_S,
			None => false,
		}
}

/// The numbers after a change of the list by a replica. `ends` says whether it may end runs, and `mute` whether the
/// list so far has someone who never speaks, or nobody.
#[cfg_attr(verus_only, verus_spec(new =>
	requires lists.number < u64::MAX,
	ensures
		new == renewed(lists, ends, mute),
		new.number == lists.number + 1,
		new.dead_below == new.number || new.dead_below == lists.dead_below,
))]
pub fn renew(lists: Lists, ends: bool, mute: bool) -> Lists {
	let number = lists.number + 1;
	let all_dead = ends || mute && lists.dead_below == lists.number;
	Lists { number, dead_below: if all_dead { number } else { lists.dead_below } }
}

#[cfg(verus_only)]
verus! {

/// Everything that matters for the property, with real times in milliseconds. Replicas have a number as a name.
pub struct World {
	pub now: int,
	pub lists: Lists,
	/// Who is on each list, and when a majority of MongoDB had it.
	pub on: Map<u64, Set<int>>,
	pub made: Map<u64, int>,
	/// The first list that a member is on.
	pub since: Map<int, u64>,
	/// Whoever never speaks. A replica keeps that for as long as it runs.
	pub mute: Set<int>,
	/// No Valkey server has a list with a lower number, and none ever gets one again.
	pub dropped: u64,
	/// What each replica knows: up to which list it is silent, and when it began the last read that counts.
	pub silent: Map<int, u64>,
	pub read_at: Map<int, int>,
	/// Until when the word of a replica for a list stands on a server.
	pub word: Map<(int, u64), int>,
	/// Who asked Valkey about a list, and the read that it relied on.
	pub asked: Set<(int, u64, int)>,
	/// The list of each confirmation, that read, and until when a worker relies on it.
	pub given: Set<(u64, int, int)>,
}

/// What can happen. It comes in any order, and any number of times.
pub enum Event {
	/// Time passes.
	Pass { to: int },
	/// A replica read the list in a transaction that also wrote, and a majority has that.
	Read { me: int, began: int, number: u64 },
	/// It read the list some other way, or gave up its connection to Valkey. It only becomes more silent.
	Hush { me: int, number: u64 },
	/// Its word is over on every server, and it knows that.
	WordOver { me: int },
	Say { me: int, list: u64, until: int, silent_s: u64, since_read_s: u64 },
	Ask { me: int, list: u64, silent_s: u64, since_read_s: u64 },
	/// Valkey confirms a run now, and the answer leaves then.
	Confirm { me: int, list: u64, read_at: int, then: int, since_read_s: u64, since_asked_s: u64 },
	/// A replica joins, or leaves, or takes others off the list.
	Renew { me: int, joins: bool, on: Set<int>, waited_s: Option<u64> },
	/// A replica that may end runs says that all older lists are dead.
	Declare { me: int, waited_s: Option<u64> },
	/// Valkey and all its copies have this list.
	Put { number: u64 },
}

pub open spec fn silent_after(silent_up_to: u64, number: u64) -> u64 {
	if number > 0 && number - 1 > silent_up_to { (number - 1) as u64 } else { silent_up_to }
}

pub open spec fn renewed(lists: Lists, ends: bool, mute: bool) -> Lists {
	let number = (lists.number + 1) as u64;
	Lists { number, dead_below: if ends || mute && lists.dead_below == lists.number { number } else { lists.dead_below } }
}

/// What a replica's clock can show after this time.
pub open spec fn shows(seconds: u64, real_ms: int) -> bool {
	real_ms - CLOCK_OFF_S * 1000 <= seconds * 1000 <= real_ms + CLOCK_OFF_S * 1000
}

/// Whether a replica may end runs. It counts from some moment at which its first list was made.
pub open spec fn entitled(w: World, me: int, waited_s: Option<u64>) -> bool {
	&&& w.on[w.lists.number].contains(me)
	&&& waited_s matches Some(waited) ==> exists|from: int|
		w.made[w.since[me]] <= from <= w.now && #[trigger] shows(waited, w.now - from)
	&&& ends(w.lists.dead_below, w.since[me], waited_s)
}

/// It is silent for all lists before this one, and no word of it stands.
pub open spec fn took_back(w: World, me: int, before: u64) -> bool {
	&&& w.silent[me] >= before - 1
	&&& forall|list: u64| #[trigger] w.word[(me, list)] <= w.now
}

pub open spec fn is_mute(w: World, list: u64) -> bool {
	||| forall|m: int| !#[trigger] w.on[list].contains(m)
	||| exists|m: int| #[trigger] w.on[list].contains(m) && w.mute.contains(m)
}

/// What the event needs, and what it changes. The decisions are the functions above, which the service calls.
pub open spec fn happens(w: World, event: Event, new: World) -> bool {
	match event {
		Event::Pass { to } => to >= w.now && new == World { now: to, ..w },
		Event::Read { me, began, number } => {
			// No read can miss a list that a majority had before it began.
			&&& began <= w.now
			&&& forall|n: u64| 0 < n <= w.lists.number && #[trigger] w.made[n] < began ==> n <= number
			&&& new == World {
				silent: w.silent.insert(me, silent_after(w.silent[me], number)),
				read_at: w.read_at.insert(me, began),
				..w
			}
		},
		Event::Hush { me, number } => new == World {
			silent: w.silent.insert(me, silent_after(w.silent[me], number)),
			..w
		},
		Event::WordOver { me } => {
			&&& forall|m: int, list: u64| m != me ==> #[trigger] new.word[(m, list)] == w.word[(m, list)]
			&&& forall|list: u64| #[trigger] new.word[(me, list)] <= w.now
			&&& new == World { word: new.word, ..w }
		},
		Event::Say { me, list, until, silent_s, since_read_s } => {
			&&& !w.mute.contains(me)
			&&& shows(since_read_s, w.now - w.read_at[me])
			&&& speaks(list, w.silent[me], silent_s, since_read_s)
			&&& new == World { word: w.word.insert((me, list), until), ..w }
		},
		Event::Ask { me, list, silent_s, since_read_s } => {
			&&& shows(since_read_s, w.now - w.read_at[me])
			&&& speaks(list, w.silent[me], silent_s, since_read_s)
			&&& new == World { asked: w.asked.insert((me, list, w.read_at[me])), ..w }
		},
		Event::Confirm { me, list, read_at, then, since_read_s, since_asked_s } => {
			&&& w.asked.contains((me, list, read_at))
			&&& list >= w.dropped
			&&& w.on[list].contains(me)
			&&& forall|m: int| #[trigger] w.on[list].contains(m) ==> !w.mute.contains(m) && w.word[(m, list)] > w.now
			&&& then >= w.now
			&&& shows(since_read_s, then - read_at)
			&&& answers(since_read_s, since_asked_s)
			&&& new == World {
				given: w.given.insert((list, read_at, then + (ARRIVES_S + LONGEST_LEASE_S) * 1000)),
				..w
			}
		},
		Event::Renew { me, joins, on, waited_s } => {
			let may = !joins && entitled(w, me, waited_s);
			let lists = renewed(w.lists, may, is_mute(w, w.lists.number));
			&&& w.lists.number < u64::MAX
			&&& lists.dead_below > w.lists.dead_below ==> took_back(w, me, lists.dead_below)
			&&& forall|m: int| #[trigger] on.contains(m) ==> joins && m == me || w.on[w.lists.number].contains(m)
			&&& new == World {
				lists,
				on: w.on.insert(lists.number, on),
				made: w.made.insert(lists.number, w.now),
				since: if joins { w.since.insert(me, lists.number) } else { w.since },
				..w
			}
		},
		Event::Declare { me, waited_s } => {
			&&& entitled(w, me, waited_s)
			&&& took_back(w, me, w.lists.number)
			&&& new == World { lists: Lists { dead_below: w.lists.number, ..w.lists }, ..w }
		},
		Event::Put { number } => {
			let below = |old: u64| if number > old { number } else { old };
			&&& number <= w.lists.number
			&&& new == World {
				dropped: below(w.dropped),
				lists: Lists { dead_below: below(w.lists.dead_below), ..w.lists },
				..w
			}
		},
	}
}

/// From a read to the end of every lease that relies on it, by a clock that is slow.
pub open spec fn longest() -> int {
	(SPEAKS_S + ANSWER_S + ARRIVES_S + LONGEST_LEASE_S + CLOCK_OFF_S) * 1000
}

/// No confirmation can be given for this list any more, for one of these reasons.
pub open spec fn dead(w: World, list: u64) -> bool {
	||| list < w.dropped
	||| is_mute(w, list)
	||| exists|m: int| #[trigger] w.on[list].contains(m) && w.silent[m] >= list && w.word[(m, list)] <= w.now
	||| exists|n: u64| list < n <= w.lists.number && #[trigger] w.made[n] + longest() < w.now
}

/// What always holds.
pub open spec fn sound(w: World) -> bool {
	&&& w.lists.dead_below <= w.lists.number
	&&& forall|list: u64| list < w.lists.dead_below ==> #[trigger] dead(w, list)
	&&& forall|n: u64| 0 < n <= w.lists.number ==> #[trigger] w.made[n] <= w.now
	&&& forall|m: int| #[trigger] w.read_at[m] <= w.now
	&&& forall|m: int, n: u64| 0 < n <= w.lists.number && #[trigger] w.made[n] < #[trigger] w.read_at[m]
		==> w.silent[m] >= n - 1
	&&& forall|m: int, list: u64, at: int, n: u64| #[trigger] w.asked.contains((m, list, at))
		&& list < n <= w.lists.number ==> at <= #[trigger] w.made[n]
	&&& forall|m: int, list: u64, at: int| #[trigger] w.asked.contains((m, list, at)) ==> at <= w.now
	&&& forall|list: u64, at: int, until: int| #[trigger] w.given.contains((list, at, until))
		==> until <= at + longest() && at <= w.now
	&&& forall|list: u64, at: int, until: int, n: u64| #[trigger] w.given.contains((list, at, until))
		&& list < n <= w.lists.number ==> at <= #[trigger] w.made[n]
	&&& forall|m: int| #[trigger] w.on[w.lists.number].contains(m) ==> 0 < w.since[m] <= w.lists.number
	&&& forall|m: int, list: u64| w.on[w.lists.number].contains(m) && w.since[m] <= list <= w.lists.number
		==> #[trigger] w.on[list].contains(m)
}

/// The 80 minutes are long enough, by the numbers above.
proof fn the_wait_is_long_enough(w: World, me: int, waited: u64, from: int)
	requires
		sound(w),
		w.on[w.lists.number].contains(me),
		w.made[w.since[me]] <= from <= w.now,
		shows(waited, w.now - from),
		waited > FORGOTTEN_S,
	ensures
		w.made[w.since[me]] + longest() < w.now,
{
}

proof fn whoever_may_end_runs_knows_that_older_lists_are_dead(w: World, me: int, waited_s: Option<u64>, list: u64)
	requires sound(w), entitled(w, me, waited_s), list < w.since[me],
	ensures dead(w, list),
{
	if w.lists.dead_below < w.since[me] {
		let waited = waited_s->Some_0;
		let from = choose|from: int| w.made[w.since[me]] <= from <= w.now && #[trigger] shows(waited, w.now - from);
		the_wait_is_long_enough(w, me, waited, from);
	}
}

proof fn dead_stays_dead(w: World, event: Event, new: World, list: u64)
	requires sound(w), happens(w, event, new), dead(w, list), list <= w.lists.number,
	ensures dead(new, list),
{
	if is_mute(w, list) {
		if exists|m: int| #[trigger] w.on[list].contains(m) {
			let m = choose|m: int| #[trigger] w.on[list].contains(m) && w.mute.contains(m);
			assert(new.on[list].contains(m));
		}
		assert(is_mute(new, list));
	} else if exists|m: int| #[trigger] w.on[list].contains(m) && w.silent[m] >= list && w.word[(m, list)] <= w.now {
		let m = choose|m: int| #[trigger] w.on[list].contains(m) && w.silent[m] >= list && w.word[(m, list)] <= w.now;
		assert(new.on[list].contains(m));
	} else if !(list < w.dropped) {
		let n = choose|n: u64| list < n <= w.lists.number && #[trigger] w.made[n] + longest() < w.now;
		assert(new.made[n] == w.made[n]);
	}
}

/// The property holds from the start, and whatever happens next.
proof fn it_stays_sound(w: World, event: Event, new: World)
	requires sound(w), happens(w, event, new),
	ensures sound(new),
{
	assert forall|list: u64| list < new.lists.dead_below implies #[trigger] dead(new, list) by {
		if list < w.lists.dead_below {
			dead_stays_dead(w, event, new, list);
		} else {
			match event {
				Event::Declare { me, waited_s } => newly_dead(w, event, new, me, waited_s, list),
				Event::Renew { me, joins, waited_s, .. } => {
					if !joins && entitled(w, me, waited_s) {
						newly_dead(w, event, new, me, waited_s, list);
					} else {
						dead_stays_dead(w, event, new, list);
					}
				},
				_ => {},
			}
		}
	}
}

/// Lists without this replica are dead, and for those with it, it is silent.
proof fn newly_dead(w: World, event: Event, new: World, me: int, waited_s: Option<u64>, list: u64)
	requires
		sound(w),
		happens(w, event, new),
		event is Declare || event is Renew,
		entitled(w, me, waited_s),
		list <= w.lists.number,
		w.silent[me] >= list,
		forall|list: u64| #[trigger] w.word[(me, list)] <= w.now,
	ensures dead(new, list),
{
	if list < w.since[me] {
		whoever_may_end_runs_knows_that_older_lists_are_dead(w, me, waited_s, list);
	} else {
		assert(w.on[list].contains(me) && w.word[(me, list)] <= w.now);
	}
	dead_stays_dead(w, event, new, list);
}

/// Any number of events, one after the other.
pub open spec fn history(worlds: Seq<World>, events: Seq<Event>) -> bool {
	&&& worlds.len() == events.len() + 1
	&&& forall|i: int| 0 <= i < events.len() ==> happens(worlds[i], #[trigger] events[i], worlds[i + 1])
}

proof fn a_dead_list_stays_dead(worlds: Seq<World>, events: Seq<Event>, list: u64, at: int)
	requires
		history(worlds, events),
		sound(worlds[0]),
		dead(worlds[0], list),
		list <= worlds[0].lists.number,
		0 <= at <= events.len(),
	ensures
		sound(worlds[at]),
		dead(worlds[at], list),
		list <= worlds[at].lists.number,
	decreases at,
{
	if at > 0 {
		let before = at - 1;
		a_dead_list_stays_dead(worlds, events, list, before);
		assert(happens(worlds[before], events[before], worlds[before + 1]));
		it_stays_sound(worlds[before], events[before], worlds[at]);
		dead_stays_dead(worlds[before], events[before], worlds[at], list);
	}
}

/// The property. After a replica may end runs, whatever happens, nobody gives a confirmation for a list from before
/// it joined.
proof fn nobody_goes_on_behind_the_back_of_whoever_ends_runs(
	worlds: Seq<World>,
	events: Seq<Event>,
	me: int,
	waited_s: Option<u64>,
	at: int,
)
	requires
		history(worlds, events),
		sound(worlds[0]),
		entitled(worlds[0], me, waited_s),
		0 <= at < events.len(),
	ensures
		events[at] matches Event::Confirm { list, .. } ==> list >= worlds[0].since[me],
{
	if let Event::Confirm { me: other, list, read_at, then, since_read_s, since_asked_s } = events[at] {
		if list < worlds[0].since[me] {
			whoever_may_end_runs_knows_that_older_lists_are_dead(worlds[0], me, waited_s, list);
			a_dead_list_stays_dead(worlds, events, list, at);
			nobody_confirms_for_a_dead_list(worlds[at], events[at], worlds[at + 1]);
		}
	}
}

proof fn nobody_confirms_for_a_dead_list(w: World, event: Event, new: World)
	requires sound(w), happens(w, event, new),
	ensures event matches Event::Confirm { list, .. } ==> !dead(w, list),
{
}

/// Whoever may end runs only because of the 80 minutes needs no Valkey to know that every lease is over that a
/// confirmation for an older list gave.
proof fn after_the_wait_every_lease_from_before_is_over(
	w: World,
	me: int,
	waited: u64,
	list: u64,
	read_at: int,
	until: int,
)
	requires
		sound(w),
		entitled(w, me, Some(waited)),
		waited > FORGOTTEN_S,
		list < w.since[me],
		w.given.contains((list, read_at, until)),
	ensures
		until < w.now,
{
	let from = choose|from: int| w.made[w.since[me]] <= from <= w.now && #[trigger] shows(waited, w.now - from);
	the_wait_is_long_enough(w, me, waited, from);
	assert(w.given.contains((list, read_at, until)) && read_at <= w.made[w.since[me]]);
}

/// The rules above are not so strict that nothing can happen. One replica joins, MongoDB is away for 20 seconds, and
/// a run goes on.
proof fn a_run_can_go_on(start: World) -> (told: (Seq<World>, Seq<Event>))
	requires
		start.now == 0,
		start.lists == (Lists { number: 0, dead_below: 0 }),
		start.dropped == 0,
		start.silent[1] == 0,
		!start.mute.contains(1),
		forall|m: int| !#[trigger] start.on[0].contains(m),
		forall|list: u64| #[trigger] start.word[(1int, list)] <= 0,
	ensures
		told.0[0] == start,
		history(told.0, told.1),
		told.1.last() is Confirm,
{
	let on = Set::<int>::empty().insert(1);
	let joined = World {
		lists: Lists { number: 1, dead_below: 1 },
		on: start.on.insert(1, on),
		made: start.made.insert(1, 0),
		since: start.since.insert(1, 1),
		..start
	};
	let read = World { silent: joined.silent.insert(1, 0), read_at: joined.read_at.insert(1, 0), ..joined };
	let later = World { now: 20_000, ..read };
	let said = World { word: later.word.insert((1, 1), 35_000), ..later };
	let asked = World { asked: said.asked.insert((1, 1, 0)), ..said };
	let until = 21_000 + (ARRIVES_S + LONGEST_LEASE_S) * 1000;
	let given = World { given: asked.given.insert((1, 0, until)), ..asked };
	let worlds = seq![start, joined, read, later, said, asked, given];
	let events = seq![
		Event::Renew { me: 1, joins: true, on, waited_s: None },
		Event::Read { me: 1, began: 0, number: 1 },
		Event::Pass { to: 20_000 },
		Event::Say { me: 1, list: 1, until: 35_000, silent_s: 20, since_read_s: 20 },
		Event::Ask { me: 1, list: 1, silent_s: 20, since_read_s: 20 },
		Event::Confirm { me: 1, list: 1, read_at: 0, then: 21_000, since_read_s: 21, since_asked_s: 1 },
	];
	assert(is_mute(start, 0));
	assert(happens(worlds[0], events[0], worlds[1]));
	assert(happens(worlds[1], events[1], worlds[2]));
	assert(happens(worlds[2], events[2], worlds[3]));
	assert(happens(worlds[3], events[3], worlds[4]));
	assert(happens(worlds[4], events[4], worlds[5]));
	assert(happens(worlds[5], events[5], worlds[6]));
	(worlds, events)
}

/// Before the first replica there is no list, and nobody has said anything.
proof fn the_start_is_sound(w: World)
	requires
		w.lists == (Lists { number: 0, dead_below: 0 }),
		forall|m: int| !#[trigger] w.on[0].contains(m),
		forall|m: int| #[trigger] w.read_at[m] <= w.now,
		w.asked == Set::<(int, u64, int)>::empty(),
		w.given == Set::<(u64, int, int)>::empty(),
	ensures sound(w),
{
}

} // verus!
