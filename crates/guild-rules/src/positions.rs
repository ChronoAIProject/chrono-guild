//! How far a runtime has come in the events of a workspace. It gets each one that is for it, and nothing counts as
//! heard before the runtime said so.

#[cfg(verus_only)]
use vstd::prelude::*;

/// Where a runtime is.
#[cfg_attr(verus_only, verus_verify)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Position {
	/// The runtime has everything up to here that is for it.
	pub acknowledged: u64,
	/// Where the batch ends that waits for a good answer. It begins after `acknowledged`.
	pub batch: Option<u64>,
	/// The event that records a disconnection. Nothing after it is for this runtime.
	pub closing: Option<u64>,
}

/// How far a reader has looked, and what of that is for them.
#[cfg_attr(verus_only, verus_verify)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Taken {
	pub through: u64,
	pub count: usize,
	pub bytes: usize,
}

/// What fits into one batch. A single event always does.
#[cfg_attr(verus_only, verus_verify)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Room {
	pub count: usize,
	pub bytes: usize,
}

/// Looks at the next event. `size` is None if it is not for this reader. Returns None if the reader stops before it.
#[cfg_attr(verus_only, verus_spec(to =>
	requires
		taken.through < sequence,
	ensures
		looks(taken, sequence, size, room, closing, to),
))]
pub fn look(taken: Taken, sequence: u64, size: Option<usize>, room: Room, closing: Option<u64>) -> Option<Taken> {
	if matches!(closing, Some(last) if sequence > last) {
		return None;
	}
	let Some(size) = size else {
		return Some(Taken { through: sequence, count: taken.count, bytes: taken.bytes });
	};
	let bytes = taken.bytes.saturating_add(size);
	if taken.count >= room.count || taken.count > 0 && bytes > room.bytes {
		return None;
	}
	Some(Taken { through: sequence, count: taken.count + 1, bytes })
}

/// The runtime has everything up to this event. An answer can come late, so it can be one that it had already.
#[cfg_attr(verus_only, verus_spec(to =>
	ensures
		reaches(position, through, to),
))]
pub fn reach(position: Position, through: u64) -> Position {
	if through <= position.acknowledged {
		return Position { batch: if waits(position) { position.batch } else { None }, ..position };
	}
	let closing = match position.closing {
		Some(last) if last > through => Some(last),
		_ => None,
	};
	Position { acknowledged: through, batch: None, closing }
}

/// Whether the stored batch still has something that the runtime does not have. An older version could keep one that
/// has nothing.
#[cfg_attr(verus_only, verus_verify(dual_spec(is_waiting)))]
#[cfg_attr(verus_only, verus_spec(waits =>
	ensures
		waits == is_waiting(position),
		waits <==> (position.batch matches Some(end) && end > position.acknowledged),
))]
pub fn waits(position: Position) -> bool {
	matches!(position.batch, Some(end) if end > position.acknowledged)
}

#[cfg(verus_only)]
verus! {

/// What `look` promises.
pub open spec fn looks(
	taken: Taken,
	sequence: u64,
	size: Option<usize>,
	room: Room,
	closing: Option<u64>,
	to: Option<Taken>,
) -> bool {
	let after_the_end = closing matches Some(last) && sequence > last;
	let sum = taken.bytes + if size is Some { size->0 as int } else { 0 };
	let bytes = if sum > usize::MAX { usize::MAX as int } else { sum };
	let full = size is Some && (taken.count >= room.count || taken.count > 0 && bytes > room.bytes);
	match to {
		Some(new) => {
			&&& !after_the_end && !full
			&&& new.through == sequence
			&&& new.count == taken.count + if size is Some { 1int } else { 0 }
			&&& new.bytes == bytes
		},
		// Nobody stops without a reason. So a batch that has nothing yet takes the next event, however large it is.
		None => after_the_end || full,
	}
}

/// What `reach` promises.
pub open spec fn reaches(position: Position, through: u64, to: Position) -> bool {
	&&& to.acknowledged == if through > position.acknowledged { through } else { position.acknowledged }
	// A batch begins at the position, so it goes when the position moves.
	&&& to.batch matches Some(end) ==> to.batch == position.batch && to.acknowledged == position.acknowledged < end
	&&& through <= position.acknowledged && is_waiting(position) ==> to.batch == position.batch
	// The runtime hears of its disconnection before the delivery ends.
	&&& to.closing == position.closing || to.closing is None && position.closing->0 <= to.acknowledged
	&&& to.closing matches Some(last) ==> last > to.acknowledged || through <= position.acknowledged
}

/// One event that a read of the database found.
pub struct Found {
	pub sequence: u64,
	pub size: Option<usize>,
}

/// How many of the first `n` are for the reader.
pub open spec fn for_them(found: Seq<Found>, n: int) -> int
	decreases n,
{
	if n <= 0 { 0 } else { for_them(found, n - 1) + if found[n - 1].size is Some { 1int } else { 0 } }
}

/// After any number of looks, the reader has everything up to `through` that is for them, and nothing after it.
proof fn a_batch_has_everything_up_to_its_end(found: Seq<Found>, states: Seq<Taken>, room: Room, closing: Option<u64>)
	requires
		states.len() == found.len() + 1,
		states[0].count == 0,
		forall|i: int| 0 <= i < found.len() ==> #[trigger] looks(
			states[i],
			found[i].sequence,
			found[i].size,
			room,
			closing,
			Some(states[i + 1]),
		),
	ensures
		states.last().count == for_them(found, found.len() as int),
		found.len() > 0 ==> states.last().through == found.last().sequence,
	decreases found.len(),
{
	if found.len() > 0 {
		let last = found.len() - 1;
		let (before, earlier) = (states.drop_last(), found.drop_last());
		assert forall|i: int| 0 <= i < last implies #[trigger] looks(
			before[i],
			earlier[i].sequence,
			earlier[i].size,
			room,
			closing,
			Some(before[i + 1]),
		) by {
			assert(looks(states[i], found[i].sequence, found[i].size, room, closing, Some(states[i + 1])));
		}
		a_batch_has_everything_up_to_its_end(earlier, before, room, closing);
		the_same_start(found, earlier, last);
		assert(looks(states[last], found[last].sequence, found[last].size, room, closing, Some(states[last + 1])));
	}
}

proof fn the_same_start(a: Seq<Found>, b: Seq<Found>, n: int)
	requires
		n <= a.len(),
		n <= b.len(),
		forall|i: int| 0 <= i < n ==> a[i] == b[i],
	ensures
		for_them(a, n) == for_them(b, n),
	decreases n,
{
	if n > 0 {
		the_same_start(a, b, n - 1);
	}
}

/// One workspace, and one runtime that is connected to it.
pub struct World {
	pub newest: int,
	/// The events that are for this runtime.
	pub events: Set<int>,
	pub position: Position,
	/// What is in the batch that waits for an answer.
	pub sent: Set<int>,
	/// What the runtime said that it has.
	pub heard: Set<int>,
	/// What somebody passed over with `seekConnection`, or what was deleted after a disconnection.
	pub given_up: Set<int>,
}

pub enum Event {
	/// Something happened in the workspace.
	Stored { sequence: int, is_for_it: bool },
	/// A replica made a batch, as far as it looked.
	Made(u64),
	/// The receiver took the batch.
	Answered,
	/// Nothing up to here was for it.
	Passed(u64),
	/// It read a stream and said that it has everything up to here.
	Acknowledged(u64),
	Sought(u64),
	/// The connection ended, and this event says so.
	Disconnected(u64),
	/// Nobody was connected any more, and everything up to here was deleted because of its age.
	Deleted(u64),
	/// Nobody was connected any more, and the receiver had refused everything for a day.
	Ended,
	Reconnected,
}

/// The events for this runtime after one position and up to another one.
pub open spec fn between(world: World, from: int, to: int) -> Set<int> {
	world.events.filter(|event: int| from < event <= to)
}

pub open spec fn happens(from: World, event: Event, to: World) -> bool {
	let at = from.position.acknowledged as int;
	match event {
		Event::Stored { sequence, is_for_it } => {
			&&& sequence > from.newest
			&&& to == World {
				newest: sequence,
				events: if is_for_it { from.events.insert(sequence) } else { from.events },
				..from
			}
		},
		Event::Made(end) => {
			&&& at < end <= from.newest
			&&& to == World { position: Position { batch: Some(end), ..from.position }, sent: between(from, at, end as int), ..from }
		},
		Event::Answered => {
			// An answer to a batch that is not stored any more changes nothing.
			&&& from.position.batch is Some
			&&& reaches(from.position, from.position.batch->0, to.position)
			&&& to == World { position: to.position, heard: from.heard.union(from.sent), ..from }
		},
		Event::Passed(end) => {
			&&& end <= from.newest && between(from, at, end as int) == Set::<int>::empty()
			&&& reaches(from.position, end, to.position)
			&&& to == World { position: to.position, ..from }
		},
		Event::Acknowledged(end) => {
			&&& end <= from.newest
			&&& reaches(from.position, end, to.position)
			&&& to == World { position: to.position, heard: from.heard.union(between(from, at, end as int)), ..from }
		},
		Event::Sought(end) => {
			&&& end <= from.newest
			&&& to == World {
				position: Position { acknowledged: end, batch: None, ..from.position },
				given_up: from.given_up.union(between(from, at, end as int)),
				..from
			}
		},
		Event::Disconnected(sequence) => {
			&&& sequence > from.newest
			&&& to == World {
				newest: sequence as int,
				events: from.events.insert(sequence as int),
				position: Position { closing: Some(sequence), ..from.position },
				..from
			}
		},
		Event::Ended => to == World { position: Position { batch: None, closing: None, ..from.position }, ..from },
		Event::Reconnected => to == World { position: Position { batch: None, closing: None, ..from.position }, ..from },
		Event::Deleted(end) => {
			&&& end <= from.newest
			&&& reaches(from.position, end, to.position)
			&&& to == World { position: to.position, given_up: from.given_up.union(between(from, at, end as int)), ..from }
		},
	}
}

/// Any number of things that happen after a runtime was connected. `start` was the newest event then.
pub open spec fn history(worlds: Seq<World>, events: Seq<Event>, start: int) -> bool {
	&&& worlds.len() == events.len() + 1
	&&& worlds[0].newest == start && worlds[0].position.acknowledged == start && worlds[0].position.batch is None
	&&& worlds[0].events == Set::<int>::empty()
	&&& forall|i: int| 0 <= i < events.len() ==> #[trigger] happens(worlds[i], events[i], worlds[i + 1])
}

/// What holds after each of these.
pub open spec fn nothing_is_missing(world: World, start: int) -> bool {
	&&& world.position.acknowledged <= world.newest
	&&& start <= world.newest
	&&& forall|event: int| #[trigger] world.events.contains(event) ==> event <= world.newest
	// Everything up to the position was heard, unless somebody gave it up.
	&&& forall|event: int| #[trigger] world.events.contains(event) && start < event <= world.position.acknowledged
		==> world.heard.contains(event) || world.given_up.contains(event)
	// The batch has everything from the position to its end.
	&&& world.position.batch matches Some(end) ==> {
		&&& world.position.acknowledged < end <= world.newest
		&&& world.sent =~= between(world, world.position.acknowledged as int, end as int)
	}
}

/// Whatever happens in whatever order, the runtime has heard every event up to its position that is for it, except
/// what somebody gave up. The rest is still to come.
proof fn no_event_is_passed_over(worlds: Seq<World>, events: Seq<Event>, start: int)
	requires
		history(worlds, events, start),
	ensures
		nothing_is_missing(worlds.last(), start),
	decreases events.len(),
{
	if events.len() > 0 {
		let last = events.len() - 1;
		let (before, earlier) = (worlds.drop_last(), events.drop_last());
		assert forall|i: int| 0 <= i < last implies #[trigger] happens(before[i], earlier[i], before[i + 1]) by {
			assert(happens(worlds[i], events[i], worlds[i + 1]));
		}
		no_event_is_passed_over(before, earlier, start);
		assert(happens(worlds[last], events[last], worlds[last + 1]));
		one_more_step(worlds[last], events[last], worlds[last + 1], start);
	}
}

/// Nothing that comes late, and nothing that comes twice, takes back what the runtime said.
proof fn only_a_seek_moves_a_position_back(worlds: Seq<World>, events: Seq<Event>)
	requires
		worlds.len() == events.len() + 1,
		forall|i: int| 0 <= i < events.len() ==> #[trigger] happens(worlds[i], events[i], worlds[i + 1]) && !(events[i] is Sought),
	ensures
		worlds[0].position.acknowledged <= worlds.last().position.acknowledged,
	decreases events.len(),
{
	if events.len() > 0 {
		let last = events.len() - 1;
		let (before, earlier) = (worlds.drop_last(), events.drop_last());
		assert forall|i: int| 0 <= i < last implies #[trigger] happens(before[i], earlier[i], before[i + 1]) && !(earlier[i] is Sought) by {
			assert(happens(worlds[i], events[i], worlds[i + 1]));
		}
		only_a_seek_moves_a_position_back(before, earlier);
		assert(happens(worlds[last], events[last], worlds[last + 1]));
	}
}

pub open spec fn stops_the_delivery(event: Event) -> bool {
	event is Disconnected || event is Reconnected || event is Ended
}

/// A runtime that was disconnected still gets its events until it has heard of that, or until its receiver has refused
/// them for a day. The last event for it can be gone because of its age.
proof fn it_hears_of_its_disconnection(worlds: Seq<World>, events: Seq<Event>, start: int, at: int, last: u64)
	requires
		history(worlds, events, start),
		0 <= at < events.len() && events[at] == Event::Disconnected(last),
		forall|i: int| at < i < events.len() ==> !stops_the_delivery(#[trigger] events[i]),
	ensures
		worlds.last().position.closing != Some(last) ==> worlds.last().heard.contains(last as int)
			|| worlds.last().given_up.contains(last as int),
{
	until_it_has_heard(worlds, events, start, at, last, events.len() as int);
}

proof fn until_it_has_heard(worlds: Seq<World>, events: Seq<Event>, start: int, at: int, last: u64, n: int)
	requires
		history(worlds, events, start),
		0 <= at < n <= events.len() && events[at] == Event::Disconnected(last),
		forall|i: int| at < i < events.len() ==> !stops_the_delivery(#[trigger] events[i]),
	ensures
		start < last && worlds[n].events.contains(last as int),
		worlds[n].position.closing == Some(last) || worlds[n].heard.contains(last as int)
			|| worlds[n].given_up.contains(last as int),
	decreases n,
{
	let step = n - 1;
	assert(happens(worlds[step], events[step], worlds[step + 1]));
	assert(step > at ==> !stops_the_delivery(events[step]));
	holds_at(worlds, events, start, n - 1);
	holds_at(worlds, events, start, n);
	if n > at + 1 {
		until_it_has_heard(worlds, events, start, at, last, n - 1);
	}
}

proof fn holds_at(worlds: Seq<World>, events: Seq<Event>, start: int, n: int)
	requires
		history(worlds, events, start),
		0 <= n <= events.len(),
	ensures
		nothing_is_missing(worlds[n], start),
{
	let (before, earlier) = (worlds.subrange(0, n + 1), events.subrange(0, n));
	assert forall|i: int| 0 <= i < n implies #[trigger] happens(before[i], earlier[i], before[i + 1]) by {
		assert(happens(worlds[i], events[i], worlds[i + 1]));
	}
	no_event_is_passed_over(before, earlier, start);
	assert(before.last() == worlds[n]);
}

proof fn one_more_step(from: World, event: Event, to: World, start: int)
	requires
		nothing_is_missing(from, start),
		happens(from, event, to),
	ensures
		nothing_is_missing(to, start),
{
	let at = from.position.acknowledged as int;
	assert forall|one: int| #[trigger] to.events.contains(one) && start < one <= to.position.acknowledged
		implies to.heard.contains(one) || to.given_up.contains(one) by {
		if one > at && from.events.contains(one) {
			assert(between(from, at, to.position.acknowledged as int).contains(one));
		}
	}
}

} // verus!
