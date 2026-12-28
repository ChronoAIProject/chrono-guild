//! What nobody in a sandbox can read.

use std::{
	collections::BTreeSet,
	env, fs, io,
	path::{Path, PathBuf},
};

use crate::settings::Failure;

/// Everything that the sandbox has to hide, so that `hidden` is hidden and what is `needed` is not.
///
/// It names what is beside the needed parts, and never a folder around them. A sandbox could open them again inside a
/// hidden folder, but then Git stops on macOS, and every command does on Linux.
pub fn beside(hidden: &[PathBuf], needed: &[PathBuf], program: &Path) -> Result<BTreeSet<PathBuf>, Failure> {
	// Git reads its settings first of all, and stops on macOS if it cannot.
	let home = env::home_dir().unwrap_or_default();
	let git = [home.join(".gitconfig"), home.join(".config/git")];
	let needed: Vec<_> = needed.iter().chain(&git).filter_map(|path| path.canonicalize().ok()).collect();
	let program = found(program).and_then(|path| path.canonicalize().ok());
	let mut all = BTreeSet::new();
	for path in hidden {
		// No sandbox on Linux hides a link.
		let path = path.canonicalize().map_err(|error| format!("{}: {error}", path.display()))?;
		// Codex starts itself in its sandbox on Linux. The program that `PATH` names can be a script that starts
		// another one, which is somewhere in the same installation.
		let installed = program.as_ref().and_then(|program| program.strip_prefix(&path).ok()?.components().next());
		let needed: Vec<_> = needed.iter().cloned().chain(installed.map(|part| path.join(part))).collect();
		add(&path, &needed, &mut all).map_err(|error| format!("{}: {error}", path.display()))?;
	}
	if let Some(path) = all.iter().find(|path| path.to_str().is_none_or(|path| path.contains(['*', '?', '[', ']']))) {
		return Err(format!("Codex cannot hide {}, because it takes the name for a pattern", path.display()).into());
	}
	let inside = |path: &PathBuf| path.ancestors().skip(1).any(|around| all.contains(around));
	Ok(all.iter().filter(|path| !inside(path)).cloned().collect())
}

fn add(path: &Path, needed: &[PathBuf], all: &mut BTreeSet<PathBuf>) -> io::Result<()> {
	if !needed.iter().any(|needed| needed != path && needed.starts_with(path)) {
		all.insert(path.into());
		return Ok(());
	}
	for entry in fs::read_dir(path)? {
		let (path, kind) = entry.and_then(|entry| Ok((entry.path(), entry.file_type()?)))?;
		if !kind.is_symlink() && !needed.contains(&path) {
			add(&path, needed, all)?;
		}
	}
	Ok(())
}

/// Where the program is that a command starts by this name.
fn found(program: &Path) -> Option<PathBuf> {
	if program.components().count() > 1 {
		return Some(program.into());
	}
	env::split_paths(&env::var_os("PATH")?).map(|folder| folder.join(program)).find(|path| path.is_file())
}

#[cfg(test)]
mod tests {
	use std::os::unix::fs::symlink;

	use super::*;
	use crate::guild::random;

	#[test]
	fn what_an_agent_needs_stays_and_everything_beside_it_is_hidden() {
		let home = env::temp_dir().join(format!("guild-runner-hidden-{}", random()));
		for folder in ["runner/work/one", "runner/sign-in", "code/repository/secrets", "keys", "tools/bin", "tools/lib"]
		{
			fs::create_dir_all(home.join(folder)).unwrap();
		}
		for file in ["notes", "tools/bin/codex", "code/other"] {
			fs::write(home.join(file), "").unwrap();
		}
		symlink(home.join("keys"), home.join("link")).unwrap();
		let home = home.canonicalize().unwrap();
		let at = |names: &[&str]| names.iter().map(|name| home.join(name)).collect::<Vec<_>>();
		let needed = at(&["runner/work/one", "code/repository", "is-not-there"]);
		let hides = |hidden: &[&str], expected: &[&str]| {
			let found = beside(&at(hidden), &needed, &home.join("tools/bin/codex")).unwrap();
			assert_eq!(found, at(expected).into_iter().collect(), "{hidden:?}");
		};
		hides(&[""], &["code/other", "keys", "notes", "runner/sign-in"]);
		hides(&["keys", "notes"], &["keys", "notes"]);
		hides(&["link"], &["keys"]);
		hides(&["code/repository/secrets"], &["code/repository/secrets"]);
		hides(&["code/repository"], &["code/repository"]);
		hides(&["tools"], &["tools/lib"]);
		hides(&["runner", "runner/sign-in"], &["runner/sign-in"]);

		let refused = |hidden: &str| beside(&at(&[hidden]), &needed, Path::new("codex")).unwrap_err().to_string();
		assert!(refused("is-not-there").contains("No such file"));
		fs::write(home.join("keys/a[b]"), "").unwrap();
		assert!(refused("keys/a[b]").contains("takes the name for a pattern"));
		fs::remove_dir_all(home).unwrap();
	}
}
