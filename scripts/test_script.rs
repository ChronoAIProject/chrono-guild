use std::{
	fs,
	io::{self, Write},
	os::unix::fs::PermissionsExt,
	path::Path,
	process::{Command, Stdio},
};

pub fn write(path: &Path, body: &str, mode: u32) -> io::Result<()> {
	let new = path.with_added_extension("new");
	let mut writer = Command::new("tee").arg(&new).stdin(Stdio::piped()).stdout(Stdio::null()).spawn()?;
	let written = writeln!(writer.stdin.take().unwrap(), "#!/bin/sh\n{body}");
	let status = writer.wait()?;
	written?;
	if !status.success() {
		return Err(io::Error::other(format!("tee failed with {status}")));
	}
	fs::set_permissions(&new, fs::Permissions::from_mode(mode))?;
	fs::rename(new, path)
}
