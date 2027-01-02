use std::{
	collections::BTreeMap,
	fs, io,
	os::unix::fs::{MetadataExt, PermissionsExt},
	path::Path,
	time::Duration,
};

use rustix::{
	fs::{Access, access},
	process::{self, Pid, Resource, Rlimit, Signal, WaitOptions},
};
use seccompiler::{
	BpfProgram, SeccompAction, SeccompCmpArgLen, SeccompCmpOp, SeccompCondition, SeccompFilter, SeccompRule,
};

use crate::Result;

pub const DISK: u64 = 512 << 20;
pub const MEMORY: u64 = 2 << 30;
pub const TIME: Duration = Duration::from_secs(90);
pub const TASKS: usize = 64;
const SCRATCH: [&str; 2] = ["/tmp", "/dev/shm"];

fn readonly(path: &Path) -> Result<()> {
	let metadata = path.symlink_metadata()?;
	if access(path, Access::WRITE_OK).is_ok() || metadata.uid() == process::getuid().as_raw() {
		return Err(format!("writable tool path {}", path.display()).into());
	}
	if metadata.is_dir() {
		for entry in fs::read_dir(path)? {
			readonly(&entry?.path())?;
		}
	}
	Ok(())
}

pub fn prepare() -> Result<()> {
	if std::process::id() != 1 || process::getuid().as_raw() != 56419 || process::getgid().as_raw() != 56419 {
		return Err("run as PID 1, user and group 56419 in a dedicated container".into());
	}
	if std::env::current_exe()? != Path::new("/builder") {
		return Err("expected the unprivileged builder image".into());
	}
	for path in ["/usr", "/opt", "/home/author", "/builder", "/etc/passwd", "/examples"] {
		readonly(Path::new(path))?;
	}
	for path in ["/", "/home", "/etc", "/var/tmp", "/run/lock"] {
		if access(path, Access::WRITE_OK).is_ok() {
			return Err(format!("writable tool path {path}").into());
		}
	}
	cleanup()?;
	Ok(())
}

// PID 1 in a private PID namespace. Descendants can change sessions and process groups.
pub fn cleanup() -> io::Result<()> {
	loop {
		match process::kill_process_group(Pid::INIT, Signal::KILL) {
			Ok(()) | Err(rustix::io::Errno::SRCH) => {}
			Err(e) => return Err(e.into()),
		}
		match process::wait(WaitOptions::NOHANG) {
			Err(rustix::io::Errno::CHILD) => break,
			Ok(None) => std::thread::sleep(Duration::from_millis(1)),
			Ok(Some(_)) | Err(rustix::io::Errno::INTR) => {}
			Err(e) => return Err(e.into()),
		}
	}
	for base in SCRATCH.into_iter().chain(["/dev/mqueue"]) {
		empty(Path::new(base))?;
	}
	Ok(())
}

fn empty(dir: &Path) -> io::Result<()> {
	for entry in fs::read_dir(dir)? {
		let entry = entry?;
		let path = entry.path();
		if entry.file_type()?.is_dir() {
			fs::set_permissions(&path, fs::Permissions::from_mode(0o700))?;
			empty(&path)?;
			fs::remove_dir(path)?;
		} else {
			fs::remove_file(path)?;
		}
	}
	Ok(())
}

pub fn restrict() -> Result<()> {
	for (resource, limit) in [(Resource::Fsize, DISK), (Resource::Nproc, TASKS as u64), (Resource::Core, 0)] {
		let value = Some(process::getrlimit(resource).maximum.unwrap_or(limit).min(limit));
		process::setrlimit(resource, Rlimit { current: value, maximum: value })?;
	}
	filter().map_err(|e| format!("cannot install seccomp filter: {e}").into())
}

fn filter() -> Result<()> {
	use libc::*;
	let calls = [
		SYS_read,
		SYS_write,
		SYS_readv,
		SYS_writev,
		SYS_pread64,
		SYS_pwrite64,
		SYS_lseek,
		SYS_close,
		SYS_close_range,
		SYS_openat,
		SYS_newfstatat,
		SYS_fstat,
		SYS_statx,
		SYS_statfs,
		SYS_fstatfs,
		SYS_faccessat,
		SYS_faccessat2,
		SYS_readlinkat,
		SYS_getdents64,
		SYS_fcntl,
		SYS_flock,
		SYS_fsync,
		SYS_fdatasync,
		SYS_ftruncate,
		SYS_mkdirat,
		SYS_unlinkat,
		SYS_renameat,
		SYS_renameat2,
		SYS_getcwd,
		SYS_chdir,
		SYS_fchdir,
		SYS_pipe2,
		SYS_dup,
		SYS_dup3,
		SYS_ppoll,
		SYS_pselect6,
		SYS_epoll_create1,
		SYS_epoll_ctl,
		SYS_epoll_pwait,
		SYS_eventfd2,
		SYS_sendfile,
		SYS_copy_file_range,
		SYS_mmap,
		SYS_mprotect,
		SYS_munmap,
		SYS_madvise,
		SYS_mremap,
		SYS_brk,
		SYS_membarrier,
		SYS_getrandom,
		SYS_futex,
		SYS_set_robust_list,
		SYS_set_tid_address,
		SYS_rseq,
		SYS_sigaltstack,
		SYS_rt_sigaction,
		SYS_rt_sigprocmask,
		SYS_rt_sigreturn,
		SYS_getpid,
		SYS_gettid,
		SYS_getppid,
		SYS_getuid,
		SYS_getgid,
		SYS_geteuid,
		SYS_getegid,
		SYS_getgroups,
		SYS_getpgid,
		SYS_setpgid,
		SYS_setsid,
		SYS_getsid,
		SYS_uname,
		SYS_clock_gettime,
		SYS_clock_getres,
		SYS_gettimeofday,
		SYS_nanosleep,
		SYS_clock_nanosleep,
		SYS_getrusage,
		SYS_sched_getaffinity,
		SYS_sched_yield,
		SYS_sysinfo,
		SYS_getcpu,
		SYS_execve,
		SYS_wait4,
		SYS_waitid,
		SYS_exit,
		SYS_exit_group,
		SYS_restart_syscall,
		#[cfg(target_arch = "x86_64")]
		SYS_arch_prctl,
	];
	let mut rules: BTreeMap<_, _> = calls.into_iter().map(|call| (call, vec![])).collect();
	#[cfg(target_arch = "x86_64")]
	for call in [
		SYS_access,
		SYS_open,
		SYS_stat,
		SYS_lstat,
		SYS_readlink,
		SYS_pipe,
		SYS_dup2,
		SYS_poll,
		SYS_select,
		SYS_mkdir,
		SYS_unlink,
		SYS_rmdir,
		SYS_rename,
		SYS_fork,
		SYS_vfork,
		SYS_getrlimit,
		SYS_epoll_wait,
		SYS_time,
	] {
		rules.insert(call, vec![]);
	}
	let only = |op, value| SeccompRule::new(vec![SeccompCondition::new(0, SeccompCmpArgLen::Qword, op, value)?]);
	let flags = CLONE_VM
		| CLONE_FS
		| CLONE_FILES
		| CLONE_SIGHAND
		| CLONE_VFORK
		| CLONE_THREAD
		| CLONE_SYSVSEM
		| CLONE_SETTLS
		| CLONE_PARENT_SETTID
		| CLONE_CHILD_SETTID
		| CLONE_CHILD_CLEARTID
		| SIGCHLD;
	let ioctl =
		|request| SeccompRule::new(vec![SeccompCondition::new(1, SeccompCmpArgLen::Dword, SeccompCmpOp::Eq, request)?]);
	rules.insert(SYS_ioctl, vec![ioctl(FIOCLEX)?, ioctl(FIONBIO)?, ioctl(FIONREAD)?, ioctl(TCGETS)?]);
	rules.insert(SYS_clone, vec![only(SeccompCmpOp::MaskedEq(!(flags as u64)), 0)?]);
	rules.insert(SYS_prlimit64, vec![only(SeccompCmpOp::Eq, 0)?]);
	rules.insert(
		SYS_prctl,
		vec![only(SeccompCmpOp::Eq, PR_SET_NAME as u64)?, only(SeccompCmpOp::Eq, PR_GET_NAME as u64)?],
	);
	// ENOSYS lets libc fall back from clone3 to clone, whose flags can be checked.
	let program: BpfProgram = SeccompFilter::new(
		rules,
		SeccompAction::Errno(ENOSYS as u32),
		SeccompAction::Allow,
		std::env::consts::ARCH.try_into()?,
	)?
	.try_into()?;
	seccompiler::apply_filter(&program)?;
	Ok(())
}

pub fn oom_kills() -> Option<u64> {
	fs::read_to_string("/sys/fs/cgroup/memory.events")
		.or_else(|_| fs::read_to_string("/sys/fs/cgroup/memory/memory.oom_control"))
		.ok()?
		.lines()
		.find_map(|s| s.strip_prefix("oom_kill ")?.parse().ok())
}

pub fn free_disk() -> io::Result<u64> {
	let mut bytes = 0;
	let mut previous = None;
	for base in SCRATCH {
		let device = fs::metadata(base)?.dev();
		if Some(device) != previous {
			let stat = rustix::fs::statvfs(base)?;
			bytes += stat.f_bfree * stat.f_frsize;
			previous = Some(device);
		}
	}
	Ok(bytes)
}

#[derive(Default)]
pub struct Usage {
	pub memory: u64,
	pub disk: u64,
	pub processes: usize,
	pub tasks: usize,
}

impl Usage {
	pub fn sample(&mut self, free: u64) -> io::Result<()> {
		let mut memory = 0;
		let mut processes = 0;
		let mut tasks = 0;
		for entry in fs::read_dir("/proc")? {
			let entry = entry?;
			if entry.file_name().as_encoded_bytes().iter().all(u8::is_ascii_digit) {
				let status = match fs::read_to_string(entry.path().join("status")) {
					Ok(s) => s,
					Err(e) if e.kind() == io::ErrorKind::NotFound || e.raw_os_error() == Some(libc::ESRCH) => continue,
					Err(e) => return Err(e),
				};
				processes += 1;
				tasks += status
					.lines()
					.find_map(|s| s.strip_prefix("Threads:"))
					.and_then(|n| n.trim().parse::<usize>().ok())
					.ok_or(io::ErrorKind::InvalidData)?;
				if let Some(rss) = status.lines().find_map(|s| s.strip_prefix("VmRSS:")) {
					memory += rss
						.split_whitespace()
						.next()
						.and_then(|s| s.parse::<u64>().ok())
						.ok_or(io::ErrorKind::InvalidData)?
						* 1024;
				}
			}
		}
		self.memory = self.memory.max(memory);
		self.disk = self.disk.max(free.saturating_sub(free_disk()?));
		self.processes = self.processes.max(processes);
		self.tasks = self.tasks.max(tasks);
		Ok(())
	}
}
