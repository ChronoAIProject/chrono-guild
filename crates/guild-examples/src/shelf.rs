//! What must survive a crash, as small files. A real product uses its database.

use std::{
	fs,
	io::{self, Write},
	path::{Path, PathBuf},
	sync::Mutex,
};

use guild_client::contract::event::Event;
use serde::{Serialize, de::DeserializeOwned};

pub struct Shelf {
	folder: PathBuf,
	taking: Mutex<()>,
}

impl Shelf {
	pub fn open(folder: &Path) -> io::Result<Self> {
		for part in ["events", "done", "own"] {
			fs::create_dir_all(folder.join(part))?;
		}
		Ok(Self { folder: folder.into(), taking: Mutex::default() })
	}

	/// Whether the event is new. If so, it is stored when this returns.
	pub fn take(&self, event: &Event) -> io::Result<bool> {
		let _one_at_a_time = self.taking.lock().expect("no holder panics");
		let name = format!("{}.json", event.id);
		if self.folder.join("done").join(&name).exists() || self.folder.join("events").join(&name).exists() {
			return Ok(false);
		}
		self.write(&self.folder.join("events").join(name), event)?;
		Ok(true)
	}

	pub fn done(&self, event: &Event) -> io::Result<()> {
		let name = format!("{}.json", event.id);
		fs::rename(self.folder.join("events").join(&name), self.folder.join("done").join(name))
	}

	/// Events that an earlier process did not finish, in their order.
	pub fn waiting(&self) -> io::Result<Vec<Event>> {
		let mut events = vec![];
		for entry in fs::read_dir(self.folder.join("events"))? {
			let path = entry?.path();
			if path.extension().is_some_and(|extension| extension == "json") {
				events.push(serde_json::from_slice::<Event>(&fs::read(path)?)?);
			}
		}
		events.sort_by_key(|event| event.sequence.get());
		Ok(events)
	}

	/// What the product keeps under this name, or nothing yet.
	pub fn read<T: DeserializeOwned + Default>(&self, name: &str) -> io::Result<T> {
		match fs::read(self.folder.join("own").join(name)) {
			Ok(bytes) => Ok(serde_json::from_slice(&bytes)?),
			Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(T::default()),
			Err(error) => Err(error),
		}
	}

	pub fn keep(&self, name: &str, value: &impl Serialize) -> io::Result<()> {
		self.write(&self.folder.join("own").join(name), value)
	}

	/// The file is there in full or not at all.
	fn write(&self, path: &Path, value: &impl Serialize) -> io::Result<()> {
		let new = path.with_extension("new");
		let mut file = fs::File::create(&new)?;
		file.write_all(&serde_json::to_vec(value)?)?;
		file.sync_all()?;
		fs::rename(&new, path)?;
		fs::File::open(path.parent().expect("it is in a folder"))?.sync_all()
	}
}
