//! The sign-in of a person that this runner keeps and renews, until the person or NyxID ends it.

use std::{
	env, fs, io, iter,
	os::unix::fs::symlink,
	path::{Path, PathBuf},
	process::Stdio,
	sync::{Arc, OnceLock},
	time::Duration,
};

use axum::{
	Router,
	extract::{Query, State},
	routing,
};
use nyxid_client::{Callback, Client, Error, NyxId, Refusal, Secret, SignInRequest, SignedIn};
use serde::{Deserialize, Serialize};
use tokio::{
	net::TcpListener,
	process::Command,
	sync::{Semaphore, mpsc, oneshot},
	time::timeout,
};

use crate::{
	secrets,
	settings::{Failure, Nyxid, Settings},
	state,
};

/// `offline_access` brings the token that gets new ones.
const SCOPES: &[&str] = &["profile", "offline_access"];
/// How long a person has to sign in.
const PATIENCE: Duration = Duration::from_secs(600);

#[derive(Clone)]
pub struct SignIn(Arc<Inner>);

struct Inner {
	at: Nyxid,
	nyxid: NyxId,
	client: Client,
	folder: PathBuf,
	/// What a person runs to sign in again.
	command: String,
	/// For whom this process works. The runtime and the owners of the agents belong to them.
	subject: OnceLock<String>,
	/// One renewal at a time, and none once this process ends.
	turn: Arc<Semaphore>,
}

/// The file. Its token counts only at the NyxID and for the client that it came from.
#[derive(Serialize, Deserialize)]
struct Kept {
	at: Nyxid,
	subject: String,
	refresh: Secret,
}

impl Kept {
	async fn withdraw(&self) -> Result<(), Failure> {
		let (nyxid, client) = self.at.reach()?;
		nyxid.revoke(&client, &self.refresh).await.map_err(|error| self.at.explain(error))
	}
}

impl Nyxid {
	fn reach(&self) -> Result<(NyxId, Client), Failure> {
		// The names in tokens have no slash at the end, and the settings may write one.
		let names = iter::once(&self.issuer).chain(&self.aliases).map(|name| name.trim_end_matches('/'));
		let nyxid = NyxId::builder(&self.issuer)
			.issuers(names)
			.product(env!("CARGO_PKG_NAME"), env!("CARGO_PKG_VERSION"))
			.build()?;
		Ok((nyxid, Client::public(&self.client)))
	}

	/// Whether a sign-in at the one counts at the other.
	fn is(&self, other: &Self) -> bool {
		(&self.issuer, &self.client) == (&other.issuer, &other.client)
	}

	fn explain(&self, error: Error) -> Failure {
		match error {
			Error::Unavailable(why) => format!("{} does not answer: {why}", self.issuer).into(),
			Error::Misconfigured => format!("{} does not accept the client `{}`", self.issuer, self.client).into(),
			Error::Refused(Refusal::Issuer) => {
				format!("{} has another name in its tokens. Add that name to `issuer` in the settings", self.issuer)
					.into()
			}
			Error::Busy | Error::Store | Error::Refused(_) => error.into(),
		}
	}
}

impl SignIn {
	pub fn new(settings: &Settings) -> Result<Self, Failure> {
		let at = settings.nyxid.clone().ok_or("the settings have no `[nyxid]`, so there is nothing to sign in to")?;
		let (nyxid, client) = at.reach()?;
		Ok(Self(Arc::new(Inner {
			at,
			nyxid,
			client,
			folder: settings.folder.clone(),
			command: format!("guild-runner sign-in --settings {}", settings.path.display()),
			subject: OnceLock::new(),
			turn: Arc::new(Semaphore::new(1)),
		})))
	}

	/// An access token. It counts only for as long as somebody is signed in.
	pub async fn token(&self) -> Result<String, Failure> {
		let turn = self.0.turn.clone().acquire_owned().await?;
		let this = self.clone();
		// When NyxID answers, the old token is used up. So the new one must reach the disk even if nobody
		// waits for this any more.
		let renewal = tokio::spawn(async move {
			let token = this.renew().await;
			drop(turn);
			token
		});
		renewal.await?
	}

	/// Call it before the process ends.
	pub async fn rest(&self) {
		let _turn = self.0.turn.acquire().await;
		self.0.turn.close();
	}

	pub fn is_there(&self) -> bool {
		self.file().exists() || self.name().exists()
	}

	async fn renew(&self) -> Result<String, Failure> {
		let _alone = self.alone().await?;
		let kept = self.kept()?.filter(|kept| kept.at.is(&self.0.at));
		let kept = kept.ok_or_else(|| format!("nobody is signed in. Run `{}`", self.0.command))?;
		if *self.0.subject.get_or_init(|| kept.subject.clone()) != kept.subject {
			return Err("somebody else signed in. Start the runner again to let it work for them".into());
		}
		secrets::remember(kept.refresh.expose());
		let (tokens, id_token) = match self.0.nyxid.refresh(&self.0.client, &kept.refresh).await {
			Ok(new) => new,
			Err(Error::Refused(_)) => return self.over("NyxID ended the sign-in"),
			Err(error) => return Err(self.0.at.explain(error)),
		};
		let kept = Kept { refresh: tokens.refresh.unwrap_or(kept.refresh), ..kept };
		secrets::remember(kept.refresh.expose());
		self.keep(&kept)?;
		// The runner takes nothing else from the ID token, so it does not matter whether one came.
		if let Err(Error::Refused(Refusal::Subject)) = id_token.check(&kept.subject).await {
			if let Err(error) = kept.withdraw().await {
				tracing::warn!(%error, "NyxID did not end the sign-in of the other person");
			}
			return self.over("NyxID gave new tokens of another person");
		}
		Ok(tokens.access.expose().into())
	}

	/// Only a person can begin a new sign-in.
	fn over(&self, why: &str) -> Result<String, Failure> {
		state::remove(&self.file())?;
		tracing::error!("{why}. The runner takes no work until you run `{}`", self.0.command);
		Err(why.into())
	}

	/// Lets a person sign in with the browser.
	pub async fn begin(&self) -> Result<(), Failure> {
		let listener = TcpListener::bind("127.0.0.1:0").await?;
		let port = listener.local_addr()?.port();
		let redirect_uri = &format!("http://127.0.0.1:{port}/callback");
		let begun = self.0.nyxid.start_sign_in(&self.0.client, &SignInRequest::new(redirect_uri).scopes(SCOPES));
		let (tell, mut visits) = mpsc::channel(1);
		let (close, closed) = oneshot::channel::<()>();
		let page = Router::new().route("/callback", routing::get(visit)).with_state(tell);
		let server = axum::serve(listener, page).with_graceful_shutdown(async { drop(closed.await) });
		let server = tokio::spawn(server.into_future());

		println!("Sign in at this address:\n\n{}\n", begun.address);
		if !show(begun.address.as_str()) {
			println!(
				"The browser must run on this machine. To use the one on your own computer, run this there first:\n\n\
				ssh -N -L {port}:127.0.0.1:{port} <this machine>\n"
			);
		}
		let arrived = async {
			loop {
				let (callback, answer): Visit = visits.recv().await.ok_or("nobody can come back any more")?;
				match self.0.nyxid.finish_sign_in(&self.0.client, begun.memory.clone(), callback).await {
					// Any page on this machine can open the address.
					Err(Error::Refused(Refusal::State)) => {
						let _ = answer.send("This is not the sign-in that waits here.");
					}
					ended => return Ok::<_, Failure>((ended, answer)),
				}
			}
		};
		let (ended, answer) = timeout(PATIENCE, arrived).await.map_err(|_| "nobody signed in within ten minutes")??;
		let kept = match ended {
			Ok(signed_in) => self.accept(signed_in).await,
			Err(error) => Err(self.0.at.explain(error)),
		};
		let _ = answer.send(match &kept {
			Ok(()) => "You are signed in. You can close this page.",
			Err(_) => "The sign-in did not work. The terminal says why.",
		});
		let _ = close.send(());
		// A browser can hold a connection open that it never uses.
		let _ = timeout(Duration::from_secs(2), server).await;
		kept
	}

	async fn accept(&self, SignedIn { person, tokens, .. }: SignedIn) -> Result<(), Failure> {
		let refresh = tokens.refresh.ok_or_else(|| {
			format!(
				"NyxID gives the client `{}` no way to stay signed in. It needs the scope `offline_access`",
				self.0.at.client
			)
		})?;
		let new = Kept { at: self.0.at.clone(), subject: person.subject, refresh };
		let old = {
			let _alone = self.alone().await?;
			let old = self.kept().unwrap_or_default();
			self.keep(&new)?;
			old
		};
		if let Some(old) = old
			&& let Err(error) = old.withdraw().await
		{
			tracing::warn!(%error, "the sign-in from before is replaced here, and NyxID did not end it");
		}
		println!(
			"You are signed in as {}. Your NyxID subject is `{}`.",
			person.name.as_deref().unwrap_or("yourself"),
			new.subject
		);
		Ok(())
	}

	/// Ends the sign-in here and at NyxID.
	pub async fn end(&self) -> Result<(), Failure> {
		let _alone = self.alone().await?;
		let Some(kept) = self.kept()? else {
			println!("Nobody was signed in.");
			return Ok(());
		};
		kept.withdraw().await.map_err(|error| format!("{error}, so you are still signed in"))?;
		state::remove(&self.file())?;
		println!("You are signed out.");
		Ok(())
	}

	fn file(&self) -> PathBuf {
		self.0.folder.join(state::SIGN_IN).join("sign-in.json")
	}

	/// Where earlier versions keep the file. It is a link now, so that one of them finds the sign-in too. It puts a
	/// file of its own there when it renews the sign-in.
	fn name(&self) -> PathBuf {
		self.0.folder.join("sign-in.json")
	}

	/// Nobody else reads or writes the file meanwhile, in this process or in another one.
	async fn alone(&self) -> Result<fs::File, Failure> {
		state::private(&self.0.folder)?;
		let lock = fs::File::create(self.0.folder.join("sign-in.lock"))?;
		let lock = tokio::task::spawn_blocking(move || lock.lock().map(|()| lock)).await??;
		state::private(&self.0.folder.join(state::SIGN_IN))?;
		match fs::symlink_metadata(self.name()) {
			Ok(about) if about.is_symlink() => return Ok(lock),
			Ok(_) => fs::rename(self.name(), self.file())?,
			Err(error) if error.kind() == io::ErrorKind::NotFound => {}
			Err(error) => return Err(error.into()),
		}
		symlink(Path::new(state::SIGN_IN).join("sign-in.json"), self.name())?;
		Ok(lock)
	}

	fn kept(&self) -> Result<Option<Kept>, Failure> {
		match fs::read(self.file()) {
			Ok(text) => Ok(Some(serde_json::from_slice(&text).map_err(|_| {
				format!("{} cannot be read. Delete it and run `{}`", self.file().display(), self.0.command)
			})?)),
			Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(None),
			Err(error) => Err(error.into()),
		}
	}

	fn keep(&self, kept: &Kept) -> io::Result<()> {
		state::put(&self.file(), kept)
	}
}

type Visit = (Callback, oneshot::Sender<&'static str>);

async fn visit(State(tell): State<mpsc::Sender<Visit>>, Query(callback): Query<Callback>) -> &'static str {
	let (answer, answered) = oneshot::channel();
	let _ = tell.send((callback, answer)).await;
	answered.await.unwrap_or("Nobody waits for a sign-in here any more.")
}

/// Opens the address if this machine seems to have a screen with somebody in front of it.
fn show(address: &str) -> bool {
	let has = |name| env::var_os(name).is_some();
	let program = match cfg!(target_os = "macos") {
		_ if has("SSH_CONNECTION") => return false,
		true => "open",
		false if has("DISPLAY") || has("WAYLAND_DISPLAY") => "xdg-open",
		false => return false,
	};
	let mut command = Command::new(program);
	command.arg(address).stdin(Stdio::null()).stdout(Stdio::null()).stderr(Stdio::null()).spawn().is_ok()
}
