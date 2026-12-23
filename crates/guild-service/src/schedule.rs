//! Five cron fields in a time zone, and the moments at which they fire.

use jiff::{
	Timestamp, ToSpan,
	civil::{Date, DateTime},
	tz::{AmbiguousOffset, TimeZone},
};

use crate::fault::Fault;

const MONTHS: [&str; 12] = ["JAN", "FEB", "MAR", "APR", "MAY", "JUN", "JUL", "AUG", "SEP", "OCT", "NOV", "DEC"];
const DAYS: [&str; 7] = ["SUN", "MON", "TUE", "WED", "THU", "FRI", "SAT"];
/// The shortest time between two firings.
const APART_MINUTES: u32 = 5;
/// 29 February can be 8 years away.
const FARTHEST_DAYS: i64 = 366 * 9;

/// Each set has one bit for each value.
#[derive(Debug)]
pub struct Schedule {
	minutes: u64,
	hours: u64,
	days: u64,
	months: u64,
	weekdays: u64,
	/// Both kinds of day are named, so either is enough.
	either_day: bool,
	zone: TimeZone,
}

fn has(set: u64, value: impl Into<i64>) -> bool {
	set & (1 << value.into()) != 0
}

/// One field: `*`, a value, a range, any of them with a step, or a list of those.
fn field(text: &str, first: u32, last: u32, names: &[&str]) -> Option<u64> {
	let value = |text: &str| {
		let named = names.iter().position(|name| name.eq_ignore_ascii_case(text));
		let number = || text.parse().ok().filter(|_| text.bytes().all(|b| b.is_ascii_digit()));
		// The names begin at the first value, which is 1 for months.
		let value = named.map(|at| at as u32 + first).or_else(number);
		value.filter(|value| (first..=last).contains(value))
	};
	let mut set = 0;
	for part in text.split(',') {
		let (range, step) = match part.split_once('/') {
			Some((range, step)) => (range, Some(step.parse::<u32>().ok().filter(|step| (1..=last).contains(step))?)),
			None => (part, None),
		};
		let (from, to) = match range.split_once('-') {
			_ if range == "*" => (first, last),
			Some((from, to)) => (value(from)?, value(to)?),
			None => (value(range)?, if step.is_some() { last } else { value(range)? }),
		};
		if from > to {
			return None;
		}
		set |= (from..=to).step_by(step.unwrap_or(1) as usize).fold(0, |set, value| set | 1 << value);
	}
	Some(set)
}

impl Schedule {
	/// `now` only decides whether it ever fires again.
	pub fn parse(cron: &str, zone: &str, now: Timestamp) -> Result<Self, Fault> {
		let wrong = || Fault::field("/source/cron", "is not a cron expression with five fields");
		let fields: Vec<&str> = cron.split_ascii_whitespace().collect();
		let [minute, hour, day, month, weekday] = fields[..] else { return Err(wrong()) };
		let mut weekdays = field(weekday, 0, 7, &DAYS).ok_or_else(wrong)?;
		// 7 is Sunday too.
		weekdays |= weekdays >> 7;
		let schedule = Self {
			minutes: field(minute, 0, 59, &[]).ok_or_else(wrong)?,
			hours: field(hour, 0, 23, &[]).ok_or_else(wrong)?,
			days: field(day, 1, 31, &[]).ok_or_else(wrong)?,
			months: field(month, 1, 12, &MONTHS).ok_or_else(wrong)?,
			weekdays,
			either_day: !day.starts_with('*') && !weekday.starts_with('*'),
			zone: TimeZone::get(zone).map_err(|_| Fault::field("/source/time_zone", "is not an IANA time zone"))?,
		};
		if schedule.too_often() {
			return Err(Fault::field("/source/cron", "fires more often than every 5 minutes"));
		}
		if schedule.after(now).is_none() {
			return Err(Fault::field("/source/cron", "never fires"));
		}
		Ok(schedule)
	}

	fn too_often(&self) -> bool {
		let minutes: Vec<u32> = (0..60).filter(|minute| has(self.minutes, *minute)).collect();
		let next_hour_too = (0..24).any(|hour| has(self.hours, hour) && has(self.hours, (hour + 1) % 24));
		let around = next_hour_too && minutes[0] + 60 - minutes[minutes.len() - 1] < APART_MINUTES;
		around || minutes.windows(2).any(|pair| pair[1] - pair[0] < APART_MINUTES)
	}

	fn on(&self, date: Date) -> bool {
		let day = has(self.days, date.day());
		let weekday = has(self.weekdays, date.weekday().to_sunday_zero_offset());
		has(self.months, date.month()) && if self.either_day { day || weekday } else { day && weekday }
	}

	/// The moment at which a clock there shows this time. One that is skipped counts as the end of the gap,
	/// and one that comes twice as the first.
	fn moment(&self, local: DateTime) -> Option<Timestamp> {
		match self.zone.to_ambiguous_timestamp(local).offset() {
			AmbiguousOffset::Unambiguous { offset } => offset.to_timestamp(local).ok(),
			AmbiguousOffset::Fold { before, .. } => before.to_timestamp(local).ok(),
			AmbiguousOffset::Gap { before, .. } => {
				let within = before.to_timestamp(local).ok()?.checked_add(1.nanosecond()).ok()?;
				self.zone.preceding(within).next().map(|change| change.timestamp())
			}
		}
	}

	/// The first firing after this moment.
	pub fn after(&self, moment: Timestamp) -> Option<Timestamp> {
		let mut date = self.zone.to_datetime(moment).date();
		for _ in 0..FARTHEST_DAYS {
			if self.on(date) {
				let hours = (0..24).filter(|hour| has(self.hours, *hour));
				let times = hours.flat_map(|hour| {
					(0..60).filter(|minute| has(self.minutes, *minute)).map(move |minute| (hour, minute))
				});
				let mut moments = times.filter_map(|(hour, minute)| self.moment(date.at(hour, minute, 0, 0)));
				if let Some(found) = moments.find(|found| *found > moment) {
					return Some(found);
				}
			}
			date = date.tomorrow().ok()?;
		}
		None
	}

	/// The last firing before `end`, from one that is known to be.
	pub fn before(&self, known: Timestamp, end: Timestamp) -> Timestamp {
		end.checked_sub(1.nanosecond()).map_or(known, |end| self.latest(known, end))
	}

	/// The last firing that is not after `now`, from one that is known not to be.
	pub fn latest(&self, known: Timestamp, now: Timestamp) -> Timestamp {
		let start = [1, 32, 366].into_iter().filter_map(|days| now.checked_sub((days * 24).hours()).ok());
		let mut starts = start.filter(|start| *start > known).filter_map(|start| self.after(start));
		let mut latest = starts.find(|found| *found <= now).unwrap_or(known);
		while let Some(next) = self.after(latest).filter(|next| *next <= now) {
			latest = next;
		}
		latest
	}
}

#[cfg(test)]
mod tests {
	use super::*;

	fn at(text: &str) -> Timestamp {
		text.parse().unwrap()
	}

	fn parse(cron: &str, zone: &str) -> Result<Schedule, Fault> {
		Schedule::parse(cron, zone, at("2026-01-01T00:00:00Z"))
	}

	fn next(cron: &str, zone: &str, from: &str, count: usize) -> Vec<String> {
		let schedule = parse(cron, zone).unwrap();
		let mut moment = at(from);
		let mut found = vec![];
		for _ in 0..count {
			moment = schedule.after(moment).unwrap();
			found.push(moment.to_string());
		}
		found
	}

	#[test]
	fn fields_mean_what_they_mean_in_cron() {
		let cases: [(&str, &str, &[&str]); 9] = [
			("0 9 * * MON-FRI", "2026-01-02T09:00:00Z", &["2026-01-05T09:00:00Z", "2026-01-06T09:00:00Z"]),
			("0 9 * * 7", "2026-01-01T00:00:00Z", &["2026-01-04T09:00:00Z", "2026-01-11T09:00:00Z"]),
			("0 9 * * 5-7", "2026-01-02T10:00:00Z", &["2026-01-03T09:00:00Z", "2026-01-04T09:00:00Z"]),
			("*/20 8-9 1 feb *", "2026-01-01T00:00:00Z", &["2026-02-01T08:00:00Z", "2026-02-01T08:20:00Z"]),
			("30/15 0 * * *", "2026-01-01T00:00:00Z", &["2026-01-01T00:30:00Z", "2026-01-01T00:45:00Z"]),
			("5,55 0,12 * * *", "2026-01-01T00:05:00Z", &["2026-01-01T00:55:00Z", "2026-01-01T12:05:00Z"]),
			// Either day is enough when both are named.
			("0 0 13 * FRI", "2026-01-09T00:00:00Z", &["2026-01-13T00:00:00Z", "2026-01-16T00:00:00Z"]),
			("0 0 29 2 *", "2026-01-01T00:00:00Z", &["2028-02-29T00:00:00Z", "2032-02-29T00:00:00Z"]),
			("0 0 31 * *", "2026-01-31T00:00:00Z", &["2026-03-31T00:00:00Z", "2026-05-31T00:00:00Z"]),
		];
		for (cron, from, expected) in cases {
			assert_eq!(next(cron, "UTC", from, 2), expected, "{cron}");
		}
	}

	#[test]
	fn a_time_that_is_skipped_fires_after_the_gap_and_one_that_repeats_fires_first() {
		// On 8 March 2026 clocks in New York go from 02:00 to 03:00, and on 1 November from 02:00 to 01:00.
		let new_york = "America/New_York";
		let spring = ["2026-03-07T07:30:00Z", "2026-03-08T07:00:00Z", "2026-03-09T06:30:00Z"];
		assert_eq!(next("30 2 * * *", new_york, "2026-03-07T00:00:00Z", 3), spring);
		let autumn = ["2026-10-31T05:30:00Z", "2026-11-01T05:30:00Z", "2026-11-02T06:30:00Z"];
		assert_eq!(next("30 1 * * *", new_york, "2026-10-31T00:00:00Z", 3), autumn);
		// The hour that is skipped and the next one are the same moment, which counts once.
		let hourly = ["2026-03-08T06:00:00Z", "2026-03-08T07:00:00Z", "2026-03-08T08:00:00Z"];
		assert_eq!(next("0 * * * *", new_york, "2026-03-08T05:30:00Z", 3), hourly);
		// Asked in the second of the two hours, it does not go back to the first.
		assert_eq!(next("30 1 * * *", new_york, "2026-11-01T06:10:00Z", 1), ["2026-11-02T06:30:00Z"]);
		// The gap is half an hour, and it begins at midnight in others.
		let lord_howe = next("15 2 * * *", "Australia/Lord_Howe", "2026-10-03T00:00:00Z", 1);
		assert_eq!(lord_howe, ["2026-10-03T15:30:00Z"]);
		assert_eq!(next("0 0 * * *", "Africa/Cairo", "2026-04-23T12:00:00Z", 1), ["2026-04-23T22:00:00Z"]);
		assert_eq!(next("0 9 * * *", "Asia/Singapore", "2026-01-01T01:00:00Z", 1), ["2026-01-02T01:00:00Z"]);
	}

	#[test]
	fn a_schedule_that_makes_no_sense_is_refused() {
		let bad = [
			"* * * *",
			"0 0 * * * *",
			"60 0 * * *",
			"0 24 * * *",
			"0 0 0 * *",
			"0 0 * 13 *",
			"0 0 * * 8",
			"5-1 0 * * *",
			"*/0 0 * * *",
			"0 0 * * MONDAY",
			"+5 0 * * *",
			", 0 * * *",
			"@daily x x x x",
			"0 0 L * *",
		];
		for cron in bad {
			assert!(parse(cron, "UTC").is_err(), "{cron}");
		}
		assert!(parse("0 0 30 2 *", "UTC").is_err(), "it never fires");
		for zone in ["Mars/Olympus", "", "+08:00"] {
			assert!(parse("0 0 * * *", zone).is_err(), "{zone}");
		}
		for (cron, allowed) in [
			("*/5 * * * *", true),
			("*/4 * * * *", false),
			("0,3 9 * * *", false),
			("2,58 * * * *", false),
			("2,58 0,23 * * *", false),
			("2,58 9 * * *", true),
		] {
			assert_eq!(parse(cron, "UTC").is_ok(), allowed, "{cron}");
		}
	}

	#[test]
	fn the_latest_missed_firing_is_found_after_any_time() {
		for (cron, known, now, latest) in [
			("*/5 * * * *", "2026-01-01T00:00:00Z", "2026-01-01T00:04:59Z", "2026-01-01T00:00:00Z"),
			("*/5 * * * *", "2026-01-01T00:00:00Z", "2026-01-01T00:05:00Z", "2026-01-01T00:05:00Z"),
			("*/5 * * * *", "2026-01-01T00:00:00Z", "2027-05-06T07:08:09Z", "2027-05-06T07:05:00Z"),
			("0 0 1 * *", "2026-01-01T00:00:00Z", "2026-07-31T00:00:00Z", "2026-07-01T00:00:00Z"),
			("0 0 29 2 *", "2028-02-29T00:00:00Z", "2031-01-01T00:00:00Z", "2028-02-29T00:00:00Z"),
		] {
			assert_eq!(parse(cron, "UTC").unwrap().latest(at(known), at(now)), at(latest), "{cron} at {now}");
		}
	}
}
