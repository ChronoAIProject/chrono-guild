//! Whole pictures for a person who looks at a workspace. Each page looks at a bounded number of documents
//! and needs a few queries, however many rows it has.

use std::collections::{BTreeMap, BTreeSet};

use guild_contract::{ask::AskState, common::*, ids::*, org::Lifecycle, runtime::*, view::*, work::*};

use crate::{
	costs::Costly,
	cx::{Cx, ENOUGH_BYTES, PAGE, Reply, Who, open_cursor, seal_cursor},
	docs::*,
	fault::Fault,
	starts::Reached,
	store::{Doc, Part, Query},
	work::ask_changed,
};

/// Rows on a page of a tree. Each can have 50 blockers.
const MOST_ITEMS: usize = 100;
/// Documents that one page takes from one of its queries.
const MOST: usize = 2000;
/// Entries in a list inside a row.
const SHOWN: usize = 10;

/// Where a page of the team begins. The departments come first.
const DEPARTMENTS: &str = "departments ";
const AGENTS: &str = "agents ";

impl Cx<'_> {
	/// Takes one document more than there is room for, to know whether there is another page. Large ones end it earlier.
	async fn rows<D: Doc>(&mut self, query: Query, room: usize) -> Result<(Vec<D>, Option<String>), Fault> {
		let Part { docs: mut found, next, .. } = self.tx.find_part(query.limit(room + 1), ENOUGH_BYTES).await?;
		let more = next.is_some() || found.len() > room;
		found.truncate(room);
		let last = found.last().filter(|_| more).map(Doc::key);
		Ok((found, last))
	}

	/// What `pick` takes from each document that fits, and whether there can be more. The documents can be large, so it
	/// never holds many of them.
	async fn related<D: Doc, T>(
		&mut self,
		mut query: Query,
		partial: &mut bool,
		mut pick: impl FnMut(D) -> T,
	) -> Result<Vec<T>, Fault> {
		let mut found = vec![];
		loop {
			let Part { mut docs, next, .. } =
				self.tx.find_part(query.clone().limit(MOST - found.len()), ENOUGH_BYTES).await?;
			self.tx.forget::<D>();
			if query.newest {
				docs.reverse();
			}
			query.after_key = docs.last().map(Doc::key);
			found.extend(docs.into_iter().map(&mut pick));
			*partial |= found.len() == MOST;
			if next.is_none() || found.len() == MOST {
				break;
			}
		}
		if query.newest {
			found.reverse();
		}
		Ok(found)
	}

	/// What `pick` takes from each of these work items, and from whether the caller may see it. They can be large, so
	/// it never holds many of them.
	pub async fn each_item<T>(
		&mut self,
		who: &Who,
		ids: impl IntoIterator<Item = &WorkItemId>,
		mut pick: impl FnMut(StoredItem, bool) -> T,
	) -> Result<BTreeMap<WorkItemId, T>, Fault> {
		let workspace = self.workspace_id();
		let mut keys: BTreeSet<String> = ids.into_iter().map(|id| within(&workspace, id)).collect();
		let mut found = BTreeMap::new();
		while !keys.is_empty() {
			self.tx.forget::<ItemDoc>();
			let Part::<ItemDoc> { docs, next, .. } =
				self.tx.find_part(Query::default().among(keys.clone()), ENOUGH_BYTES).await?;
			match next {
				Some(last) => keys = keys.split_off(&format!("{last}\0")),
				None => keys.clear(),
			}
			let seen = self.visible_among(who, docs.iter().map(|doc| doc.item.id.clone()).collect()).await?;
			for ItemDoc { item, .. } in docs {
				let (id, seen) = (item.id.clone(), seen.contains(&item.id));
				found.insert(id, pick(item.bare(), seen));
			}
		}
		Ok(found)
	}

	/// Reads all these documents at once. After that, `get` has each of them.
	pub async fn load<D: Doc>(&mut self, ids: impl IntoIterator<Item = String>) -> Result<BTreeMap<String, D>, Fault> {
		let workspace = self.workspace_id();
		let keys: BTreeSet<String> = ids.into_iter().map(|id| within(&workspace, id)).collect();
		self.tx.load::<D>(keys.clone()).await?;
		let mut found = BTreeMap::new();
		for key in keys {
			if let Some(doc) = self.tx.get(&key).await? {
				found.insert(key, doc);
			}
		}
		Ok(found)
	}

	fn as_of(&self) -> Sequence {
		Sequence::new(self.workspace().sequence).unwrap_or_default()
	}
}

pub fn reads_all(who: &Who) -> bool {
	who.connection().is_none_or(|connection| connection.scopes.contains(&Scope::WorkspaceRead))
}

pub async fn get_team(cx: &mut Cx<'_>) -> Result<Reply, Fault> {
	let who = cx.look_around().await?;
	let query: AgentQuery = cx.query()?;
	let work = cx.work_to_give(&who, &query).await?;
	let limit = query.limit.map_or(PAGE, |n| n as usize);
	let cursor = query.cursor.map(|cursor| open_cursor(&cursor)).transpose()?;
	let all = Query::default().is("workspace", cx.workspace_id().as_str());
	let bad = || Fault::field("cursor", "is not a cursor from this list");
	let (mut departments, mut next, mut after) = (vec![], None, None);
	match cursor.as_deref().map(|cursor| (cursor.strip_prefix(DEPARTMENTS), cursor.strip_prefix(AGENTS))) {
		Some((None, None)) => return Err(bad()),
		Some((None, Some(key))) => after = Some(key.to_owned()),
		from => {
			let from = from.and_then(|(key, _)| key).map(str::to_owned);
			let (found, more): (Vec<DepartmentDoc>, _) = cx.rows(all.clone().after(from), limit).await?;
			next = more.map(|key| format!("{DEPARTMENTS}{key}"));
			departments = found;
		}
	}
	let mut agents = vec![];
	if next.is_none() {
		// With no room left, this only says whether there is an agent at all.
		let (found, more): (Vec<AgentDoc>, _) = cx.rows(all.after(after), limit - departments.len()).await?;
		let full = departments.len() == limit;
		next = more.or_else(|| full.then(String::new)).map(|key| format!("{AGENTS}{key}"));
		agents = found;
	}
	let mut partial = false;
	let agents = agents.into_iter().map(|doc| doc.agent).filter(|agent| agent.state != AgentState::Archived);
	let agents: Vec<Agent> = agents.collect();
	let reached = cx.reached(&agents).await?;
	let marks = cx.may_start_each(&who, &agents, &reached, work.as_ref()).await?;
	let mut agents = cx.team_agents(&who, agents, &reached, &mut partial).await?;
	agents.iter_mut().zip(marks).for_each(|(agent, may_start)| agent.may_start = may_start);
	let departments = departments.into_iter().map(|doc| doc.department).filter(|d| d.state == Lifecycle::Active);
	let team = Team {
		coordinator: cx.workspace().workspace.coordinator.clone(),
		departments: departments.map(team_department).collect(),
		agents,
		partial,
		as_of: cx.as_of(),
		next_cursor: next.as_deref().map(seal_cursor),
	};
	Reply::json(200, &team)
}

fn team_department(department: guild_contract::org::Department) -> TeamDepartment {
	let person = department.members.iter().any(|party| matches!(party, Party::Member(_)));
	TeamDepartment {
		id: department.id,
		revision: department.revision,
		name: department.name,
		leader: department.leader.as_ref().and_then(Leader::agent).cloned(),
		led_by: department.leader,
		person,
		member_count: department.members.len() as u32,
		roles: department.roles,
		max_concurrent_runs: department.max_concurrent_runs,
	}
}

impl Cx<'_> {
	async fn team_agents(
		&mut self,
		who: &Who,
		agents: Vec<Agent>,
		reached: &Reached,
		partial: &mut bool,
	) -> Result<Vec<TeamAgent>, Fault> {
		if agents.is_empty() {
			return Ok(vec![]);
		}
		// What an agent does is for those who may read its work.
		let (all, own) = (reads_all(who), self.own_ids(who).await?);
		let shown = |id: &str| all || own.contains(id);
		let ids: Vec<&str> = agents.iter().map(|agent| agent.id.as_str()).collect();
		let theirs: Vec<&str> = ids.iter().copied().filter(|id| shown(id)).collect();

		let mut departments: BTreeMap<String, Vec<DepartmentId>> = BTreeMap::new();
		let mut found: Vec<DepartmentDoc> =
			self.related(Query::default().one_of("member", ids.iter().copied()), partial, |doc| doc).await?;
		found.retain(|doc| doc.department.state == Lifecycle::Active);
		for DepartmentDoc { department, .. } in found {
			for party in &department.members {
				departments.entry(party_id(party).to_owned()).or_default().push(department.id.clone());
			}
		}
		let mut runs: BTreeMap<String, Vec<(RunId, WorkItemId)>> = BTreeMap::new();
		let working = Query::default().one_of("active_holder", theirs.iter().copied());
		let short =
			|RunDoc { run, .. }: RunDoc| (party_id(&run.holder).to_owned(), (run.id.clone(), run.work_item_id.clone()));
		for (holder, run) in self.related(working, partial, short).await? {
			let runs = runs.entry(holder).or_default();
			if runs.len() < SHOWN {
				runs.push(run);
			}
		}
		let named = |StoredItem { root_id, key, title, .. }: StoredItem, _| (root_id, key, title);
		let items = self.each_item(who, runs.values().flatten().map(|(_, item)| item), named).await?;
		let mut asks: BTreeMap<String, Vec<TeamAsks>> = BTreeMap::new();
		let open = Query::default().one_of("open_to", theirs.iter().copied());
		let short = |AskDoc { ask, .. }: AskDoc| (ask_changed(&ask).kind, party_id(&ask.to).to_owned());
		for (kind, to) in self.related(open, partial, short).await? {
			let asks = asks.entry(to).or_default();
			match asks.iter_mut().find(|asks| asks.kind == kind) {
				Some(asks) => asks.count += 1,
				None => asks.push(TeamAsks { kind, count: 1 }),
			}
		}
		let runtimes: BTreeSet<&RuntimeId> = agents.iter().map(|agent| &agent.runtime_id).collect();
		let keys: BTreeSet<String> = runtimes.iter().map(|id| id.to_string()).collect();
		let names: Vec<RuntimeDoc> = self.tx.find(Query::default().among(keys)).await?;
		let names: BTreeMap<RuntimeId, String> =
			names.into_iter().map(|doc| (doc.runtime.id, doc.runtime.name)).collect();

		let row = |agent: Agent| {
			let id = agent.id.as_str();
			let mut department_ids = departments.remove(id).unwrap_or_default();
			let department_count = department_ids.len() as u32;
			department_ids.truncate(SHOWN);
			let work = |(run_id, work_item_id): (RunId, WorkItemId)| {
				let (root_id, key, title) = items.get(&work_item_id)?.clone();
				Some(TeamWork { run_id, work_item_id, root_id, key, title })
			};
			let may = shown(id);
			TeamAgent {
				department_ids,
				department_count,
				works_on: may.then(|| runs.remove(id).unwrap_or_default().into_iter().filter_map(work).collect()),
				asks: may.then(|| asks.remove(id).unwrap_or_default()),
				connected: reached.connection(&agent).is_some(),
				last_seen_at: reached.last(&agent),
				runtime_name: names.get(&agent.runtime_id).cloned().unwrap_or_default(),
				id: agent.id,
				revision: agent.revision,
				name: agent.name,
				runtime_id: agent.runtime_id,
				external_id: agent.external_id,
				capabilities: agent.capabilities,
				supports: agent.supports,
				state: agent.state,
				enabled: agent.enabled,
				calls_by_itself: agent.calls_by_itself,
				takes_work: agent.takes_work,
				active_runs: agent.active_runs,
				max_concurrent_runs: agent.max_concurrent_runs,
				may_start: None,
			}
		};
		Ok(agents.into_iter().map(row).collect())
	}
}

pub async fn get_work_tree(cx: &mut Cx<'_>) -> Result<Reply, Fault> {
	let who = cx.enter().await?;
	let query: PageQuery = cx.query()?;
	let limit = query.limit.map_or(PAGE, |n| n as usize).min(MOST_ITEMS);
	let after = query.cursor.map(|cursor| open_cursor(&cursor)).transpose()?;
	let root_id = cx.visible_item(&who).await?.item.root_id.clone();
	let tree = Query::default().is("root", root_id.as_str()).after(after);
	let (docs, next): (Vec<ItemDoc>, _) = cx.rows(tree, limit).await?;

	let mut partial = false;
	let looked = docs.len();
	let seen = cx.visible_among(&who, docs.iter().map(|doc| doc.item.id.clone()).collect()).await?;
	let mut limits = cx.used_up_limits(&who, &docs).await?;
	let mut items: Vec<_> = docs.into_iter().map(|doc| doc.item).collect();
	items.retain(|item| seen.contains(&item.id));
	let left_out = (looked - items.len()) as u32;
	let ids = || items.iter().map(|item| item.id.as_str());
	let asked = Query::default().one_of("item", ids()).is("state", "open");
	let mut asks: BTreeMap<WorkItemId, Vec<TreeAsk>> = BTreeMap::new();
	let short = |AskDoc { ask, .. }: AskDoc| {
		debug_assert_eq!(ask.state, AskState::Open);
		let row = TreeAsk { kind: ask_changed(&ask).kind, id: ask.id, to: ask.to, pass_reason: ask.pass_reason };
		(ask.work_item_id, row)
	};
	for (id, row) in cx.related(asked, &mut partial, short).await? {
		if let Some(id) = id {
			asks.entry(id).or_default().push(row);
		}
	}
	let claimed: Vec<&str> = items.iter().filter(|item| item.fence.is_some()).map(|item| item.id.as_str()).collect();
	let short = |RunDoc { run, .. }: RunDoc| {
		let Run { id, holder, state, work_item_id, .. } = run.bare();
		(work_item_id, TreeRun { id, holder, state })
	};
	let claimed = Query::default().one_of("item", claimed).newest_first();
	// In the order of their ids, so the last one stays.
	let mut runs: BTreeMap<WorkItemId, TreeRun> = cx.related(claimed, &mut partial, short).await?.into_iter().collect();

	let blockers: BTreeSet<&WorkItemId> = items.iter().flat_map(|item| &item.blocked_by).collect();
	partial |= blockers.len() > MOST;
	let unknown = |id| TreeBlocker { id, root_id: None, key: None, title: None, status: None, closed: false };
	let blocker = |item: StoredItem, seen| {
		let elsewhere = item.root_id != root_id;
		let shown = |item: StoredItem| TreeBlocker {
			closed: item.is_over(),
			id: item.id,
			root_id: Some(item.root_id),
			key: Some(item.key),
			title: Some(item.title),
			status: Some(item.status),
		};
		elsewhere.then(|| if seen { shown(item) } else { unknown(item.id) })
	};
	let mut known = cx.each_item(&who, blockers.iter().copied().take(MOST), blocker).await?;
	let row = |id: &WorkItemId| known.remove(id).unwrap_or_else(|| Some(unknown(id.clone())));
	let outside: Vec<TreeBlocker> = blockers.into_iter().filter_map(row).collect();

	let mut named: BTreeSet<String> = BTreeSet::new();
	let row = |item: StoredItem| {
		let asks = asks.remove(&item.id).unwrap_or_default();
		let last_run = runs.remove(&item.id);
		let parties = asks.iter().map(|ask| &ask.to).chain(last_run.as_ref().map(|run| &run.holder));
		let mut agents: Vec<String> = parties
			.filter_map(|party| match party {
				Party::Agent(id) => Some(id.to_string()),
				Party::Member(_) => None,
			})
			.collect();
		if let Some(Assignee::Agent(id)) = &item.assignee {
			agents.push(id.to_string());
		}
		named.extend(agents);
		TreeItem {
			used_up_limit: limits.remove(&item.id),
			closed: item.is_over(),
			id: item.id,
			key: item.key,
			revision: item.revision,
			title: item.title,
			status: item.status,
			holds: item.holds,
			parent_id: item.parent_id,
			department_id: item.department_id,
			assignee: item.assignee,
			last_run,
			blocked_by: item.blocked_by,
			asks,
			handoffs: item.handoffs,
			created_at: item.created_at,
			updated_at: item.updated_at,
		}
	};
	let items: Vec<TreeItem> = items.into_iter().map(Costly::bare).map(row).collect();
	let agents: BTreeMap<String, AgentDoc> = cx.load(named).await?;
	let agents = agents.into_values().map(|AgentDoc { agent, .. }| TreeAgent {
		id: agent.id,
		name: agent.name,
		runtime_id: agent.runtime_id,
		external_id: agent.external_id,
		state: agent.state,
	});
	let tree = WorkTree {
		root_id,
		items,
		agents: agents.collect(),
		outside,
		left_out,
		partial,
		as_of: cx.as_of(),
		next_cursor: next.as_deref().map(seal_cursor),
	};
	Reply::json(200, &tree)
}
