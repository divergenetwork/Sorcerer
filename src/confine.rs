//! What confines a script: the program run again as a launcher, which
//! shuts itself in and then becomes the script's Python.
//!
//! The proxy beside this tool answers on the container's loopback with
//! no credential: the civilization as this tool, and Postgres as its
//! administrator, the image's database with every agent's wheels in
//! it. So what an agent's script may reach decides what one agent may
//! do to every other, and a script is run where it reaches nothing
//! but what it is given.
//!
//! The server runs `sorcerer --launch <order>`, the [`Order`] as JSON,
//! with the script's three pipes as its own. Two steps follow, each a
//! process of its own with one thread:
//!
//! 1. **The launcher** runs the next step, waits for it, and ends
//!    everything of the script: [`launch`].
//! 2. **The confined** step puts on every other layer and becomes the
//!    script's Python: [`confined`].
//!
//! The rules:
//!
//! 1. **Every layer is put on, or the script is not run.** A layer
//!    that cannot be put on ends the launcher, with why, before any of
//!    the script is run.
//! 2. **No network.** seccomp refuses every socket but a Unix one, and
//!    no other descriptor is open: the proxy cannot be reached. Where
//!    the kernel can, Landlock refuses every port besides, from Linux
//!    6.7 for TCP: a second wall, and not one that is required.
//! 3. **No other process.** It runs as an account nothing else runs as,
//!    so it signals nothing but what it started, and it reads of no
//!    process. That another is there it can tell. When its first process
//!    ends, by itself or killed, the launcher ends every other.
//! 4. **No capability.** It runs as the image's `script`, an account
//!    with nothing, and cannot become another.
//! 5. **Only the files it is given.** Landlock lets it read what the
//!    order names to read, run what it names to run, and write where
//!    it names to write, and nothing else in the container.
//! 6. **Only the kernel it needs.** seccomp refuses what makes a
//!    namespace or a mount, what reads another process, what loads a
//!    program into the kernel, and what keeps memory or messages that
//!    outlive every process.
//! 7. **It ends when the launcher is told to end it**, or when the
//!    launcher is gone, and the launcher ends only once every process
//!    of the script has: [`launch`]'s caller then knows nothing of the
//!    script is left running. Where the launcher is itself killed, the
//!    script's first process ends with it, and [`end`] ends the rest.
//!
//! None of it needs a capability that a container is not given: there is
//! no namespace here, since making one needs `CAP_SYS_ADMIN`.
//!
//! What is not closed: the time the processor takes, which a script
//! can measure; and a Unix socket somewhere in the container that
//! anyone may write to, which Landlock does not stop a script
//! connecting to before Linux 7.1. The image has none.

use std::path::PathBuf;

use serde::{Deserialize, Serialize};

/// What the launcher is told: the program to become, and what it may
/// reach.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Order {
    /// The program to become: the script's Python.
    pub program: PathBuf,
    /// Its arguments.
    pub arguments: Vec<String>,
    /// Its environment, whole: nothing of the launcher's is passed on.
    pub environment: Vec<(String, String)>,
    /// The folder it starts in.
    pub directory: PathBuf,
    /// The account it runs as, by its user and its group.
    pub account: (u32, u32),
    /// What it may read: files, and folders with everything in them.
    pub read: Vec<PathBuf>,
    /// What it may run, and read: files.
    pub execute: Vec<PathBuf>,
    /// Where it may write, and read: folders, with everything in them.
    pub write: Vec<PathBuf>,
    /// How large a file it may make, in bytes.
    pub largest_file: u64,
}

#[cfg(target_os = "linux")]
pub use linux::{confined, end, launch};

#[cfg(target_os = "linux")]
mod linux {
    use std::collections::BTreeMap;
    use std::io::Read as _;
    use std::os::fd::AsRawFd as _;
    use std::os::unix::fs::OpenOptionsExt as _;
    use std::os::unix::process::CommandExt as _;
    use std::path::Path;
    use std::process::Command;

    use landlock::{ABI, Access as _, AccessFs, AccessNet, BitFlags, RulesetAttr as _, RulesetCreatedAttr as _, RulesetStatus, Scope, path_beneath_rules};
    use nix::fcntl::{FcntlArg, FdFlag, fcntl};
    use nix::errno::Errno;
    use nix::sys::prctl::{set_child_subreaper, set_no_new_privs, set_pdeathsig};
    use nix::sys::resource::{Resource, setrlimit};
    use nix::sys::signal::{SigSet, Signal, kill};
    use nix::sys::wait::{WaitPidFlag, WaitStatus, waitpid};
    use nix::unistd::{Gid, Pid, Uid, setgroups, setresgid, setresuid, setsid};
    use seccompiler::{BpfProgram, SeccompAction, SeccompCmpArgLen, SeccompCmpOp, SeccompCondition, SeccompFilter, SeccompRule, TargetArch, sock_filter};

    use super::Order;

    /// The devices a script may read and write, and those it may read.
    const WRITTEN: [&str; 1] = ["/dev/null"];
    const READ: [&str; 3] = ["/dev/urandom", "/dev/random", "/dev/zero"];

    /// How many descriptors a script may have open.
    const OPEN: u64 = 4096;

    /// An account that nothing runs as.
    const NOBODY: u32 = 61235;

    /// Why a step failed, with what it was doing.
    fn failed(what: &str) -> impl Fn(nix::errno::Errno) -> String + '_ {
        move |error| format!("{what}: {error}")
    }

    /// The order, read.
    fn read(order: &str) -> Result<Order, String> {
        serde_json::from_str(order).map_err(|error| format!("the order could not be read: {error}"))
    }

    /// Kill every process of the account `user`, whatever it did to be
    /// apart. The rules:
    ///
    /// 1. **All of them at once.** The kernel is told to signal every
    ///    process the asker may, and while it does none can start another
    ///    unseen.
    /// 2. **Only them.** The asker may signal the account's and no other,
    ///    because for that moment it acts as the account, and is itself of
    ///    one that nothing runs as.
    /// 3. **None can signal back.** What it is of, and what it was, are not
    ///    the account.
    fn killed(user: u32) -> Result<(), String> {
        if user == 0 || user == NOBODY {
            return Err("a script is not run as root".to_string());
        }
        let root = Uid::from_raw(0);
        // Rules 2 and 3.
        setresuid(Uid::from_raw(NOBODY), Uid::from_raw(user), root).map_err(failed("the script's account could not be acted as"))?;
        // Rule 1.
        let told = match kill(Pid::from_raw(-1), Signal::SIGKILL) {
            // There was none.
            Ok(()) | Err(Errno::ESRCH | Errno::EPERM) => Ok(()),
            Err(error) => Err(format!("the script's processes could not be ended: {error}")),
        };
        setresuid(root, root, root).map_err(failed("the script's account could not be left"))?;
        told
    }

    /// Whether a process of the account `user` is running still.
    fn running(user: u32) -> Result<bool, String> {
        let unread = |error: std::io::Error| format!("the processes could not be listed: {error}");
        for process in std::fs::read_dir("/proc").map_err(unread)?.flatten() {
            if !process.file_name().to_string_lossy().bytes().all(|byte| byte.is_ascii_digit()) {
                continue;
            }
            // One that is gone since is not running.
            let Ok(status) = std::fs::read_to_string(process.path().join("status")) else { continue };
            let stated = |name: &str| status.lines().find_map(|line| line.strip_prefix(name)).and_then(|rest| rest.split_whitespace().next());
            if stated("Uid:") == Some(user.to_string().as_str()) && !matches!(stated("State:"), Some("Z" | "X")) {
                return Ok(true);
            }
        }
        Ok(false)
    }

    /// End every process of the account `user`, and wait until none is
    /// left: rule 7, where the launcher that should have is gone.
    pub fn end(user: u32) -> Result<(), String> {
        killed(user)?;
        while running(user)? {
            std::thread::sleep(std::time::Duration::from_millis(5));
        }
        Ok(())
    }

    /// The launcher: rules 1, 3 and 7. The answer is the script's
    /// exit code; of a script that a signal ended, 128 and the
    /// signal's number, as a shell says it.
    ///
    /// It holds one end of a pipe for as long as it lives, and the
    /// confined step reads the other to know that it still does.
    pub fn launch(order: &str) -> Result<i32, String> {
        let account = read(order)?.account.0;
        // Nothing is open but the script's three pipes: a descriptor
        // more would be a way out.
        let own = std::fs::read_dir("/proc/self/fd").map_err(|error| format!("the open descriptors could not be listed: {error}"))?;
        for descriptor in own.flatten() {
            let number: i32 = descriptor.file_name().to_string_lossy().parse().unwrap_or(-1);
            // The listing itself is one, of this process's own folder.
            let listing = std::fs::read_link(descriptor.path()).is_ok_and(|target| target == Path::new(&format!("/proc/{}/fd", std::process::id())));
            if number > 2 && !listing {
                return Err(format!("the descriptor {number} is open, and a script is given three"));
            }
        }
        // Rule 7: nothing of a script before this one is there.
        end(account)?;
        // What the script leaves without a parent is this process's, to
        // be waited for.
        set_child_subreaper(true).map_err(failed("the script's processes could not be answered for"))?;
        // Rule 7: the two signals are waited for, and not delivered.
        let mut waited = SigSet::empty();
        waited.add(Signal::SIGTERM);
        waited.add(Signal::SIGCHLD);
        waited.thread_block().map_err(failed("the signals could not be held"))?;
        // What says this process lives: the confined step inherits the
        // reading end, and this process alone has the writing end.
        let (alive, living) = std::io::pipe().map_err(|error| format!("a pipe could not be made: {error}"))?;
        fcntl(&alive, FcntlArg::F_SETFD(FdFlag::empty())).map_err(failed("the pipe could not be passed on"))?;
        let program = std::env::current_exe().map_err(|error| format!("the launcher could not find itself: {error}"))?;
        let script = Command::new(program).arg("--confined").arg(order).arg(alive.as_raw_fd().to_string()).spawn().map_err(|error| format!("the confined step could not be run: {error}"))?;
        let script = Pid::from_raw(script.id() as i32);
        drop(alive);
        let mut ended = None;
        while ended.is_none() {
            // Rule 7: told to end it. It may not be the account's yet, so
            // it is named.
            if waited.wait().map_err(failed("the signals could not be waited for"))? == Signal::SIGTERM {
                let _ = kill(script, Signal::SIGKILL);
            }
            // Whatever ended, the script's first process or one it left.
            loop {
                match waitpid(None, Some(WaitPidFlag::WNOHANG)) {
                    Ok(WaitStatus::Exited(process, code)) if process == script => ended = Some(code),
                    Ok(WaitStatus::Signaled(process, signal, _)) if process == script => ended = Some(128 + signal as i32),
                    Ok(WaitStatus::StillAlive) | Err(Errno::ECHILD) => break,
                    Ok(_) | Err(Errno::EINTR) => {}
                    Err(error) => return Err(format!("the script could not be waited for: {error}")),
                }
            }
        }
        // Rule 3: every other goes with it, and is waited for.
        killed(account)?;
        loop {
            match waitpid(None, None) {
                Err(Errno::ECHILD) => break,
                Ok(_) | Err(Errno::EINTR) => {}
                Err(error) => return Err(format!("the script's processes could not be waited for: {error}")),
            }
        }
        drop(living);
        Ok(ended.unwrap_or(1))
    }

    /// Rule 5.
    fn landlocked(order: &Order) -> Result<(), String> {
        // A rule for a path that is not there is no rule: each is there.
        for path in order.read.iter().chain(&order.execute).chain(&order.write) {
            if !path.exists() {
                return Err(format!("{} is not there, and the script is to reach it", path.display()));
            }
        }
        let failed = |error: landlock::RulesetError| format!("Landlock could not be put on: {error}");
        // Every right the newest kernel knows is refused, as far as
        // this kernel knows them, and then given where it is given.
        let abi = ABI::V10;
        let reading = AccessFs::ReadFile | AccessFs::ReadDir;
        let writing: BitFlags<AccessFs> = AccessFs::from_all(abi) & !(AccessFs::Execute | AccessFs::MakeChar | AccessFs::MakeBlock | AccessFs::IoctlDev);
        let status = landlock::Ruleset::default()
            .handle_access(AccessFs::from_all(abi))
            .map_err(failed)?
            // Rule 2, where the kernel can: no port is given.
            .handle_access(AccessNet::from_all(abi))
            .map_err(failed)?
            .scope(Scope::from_all(abi))
            .map_err(failed)?
            .create()
            .map_err(failed)?
            .add_rules(path_beneath_rules(&order.read, reading))
            .map_err(failed)?
            .add_rules(path_beneath_rules(&order.execute, AccessFs::ReadFile | AccessFs::Execute))
            .map_err(failed)?
            .add_rules(path_beneath_rules(&order.write, writing))
            .map_err(failed)?
            .add_rules(path_beneath_rules(WRITTEN, AccessFs::ReadFile | AccessFs::WriteFile))
            .map_err(failed)?
            .add_rules(path_beneath_rules(READ, AccessFs::ReadFile))
            .map_err(failed)?
            .restrict_self()
            .map_err(failed)?;
        // Rule 1.
        if status.ruleset == RulesetStatus::NotEnforced {
            return Err("this kernel has no Landlock, and a script is not run without it".to_string());
        }
        Ok(())
    }

    /// One filter: every system call of `rules` answers `errno`.
    fn refusing(rules: BTreeMap<i64, Vec<SeccompRule>>, errno: i32, architecture: TargetArch) -> Result<BpfProgram, String> {
        SeccompFilter::new(rules, SeccompAction::Allow, SeccompAction::Errno(errno as u32), architecture).and_then(TryInto::try_into).map_err(|error| format!("a seccomp filter could not be made: {error}"))
    }

    /// A rule that an argument meets a condition.
    fn when(argument: u8, length: SeccompCmpArgLen, comparison: SeccompCmpOp, value: u64) -> Result<SeccompRule, String> {
        SeccompCondition::new(argument, length, comparison, value).and_then(|condition| SeccompRule::new(vec![condition])).map_err(|error| format!("a seccomp rule could not be made: {error}"))
    }

    /// Rule 6: the filters, each put on after the one before it.
    fn filters() -> Result<Vec<BpfProgram>, String> {
        let architecture: TargetArch = std::env::consts::ARCH.try_into().map_err(|error| format!("seccomp is not known for this processor: {error}"))?;
        // What is refused outright: what makes a namespace or a mount,
        // what reaches another process, the kernel's keys or its tracing.
        let mut refused: Vec<i64> = vec![
            libc::SYS_unshare,
            libc::SYS_setns,
            libc::SYS_mount,
            libc::SYS_umount2,
            libc::SYS_pivot_root,
            libc::SYS_chroot,
            libc::SYS_fsopen,
            libc::SYS_fsconfig,
            libc::SYS_fsmount,
            libc::SYS_fspick,
            libc::SYS_move_mount,
            libc::SYS_open_tree,
            libc::SYS_mount_setattr,
            libc::SYS_ptrace,
            libc::SYS_process_vm_readv,
            libc::SYS_process_vm_writev,
            libc::SYS_process_madvise,
            libc::SYS_pidfd_getfd,
            libc::SYS_kcmp,
            libc::SYS_bpf,
            libc::SYS_perf_event_open,
            libc::SYS_keyctl,
            libc::SYS_add_key,
            libc::SYS_request_key,
            libc::SYS_io_uring_setup,
            libc::SYS_io_uring_enter,
            libc::SYS_io_uring_register,
            libc::SYS_userfaultfd,
            libc::SYS_open_by_handle_at,
            libc::SYS_name_to_handle_at,
            libc::SYS_kexec_load,
            libc::SYS_init_module,
            libc::SYS_finit_module,
            libc::SYS_delete_module,
            libc::SYS_personality,
            libc::SYS_fanotify_init,
            libc::SYS_syslog,
            libc::SYS_quotactl,
            libc::SYS_quotactl_fd,
            libc::SYS_lookup_dcookie,
            libc::SYS_sethostname,
            libc::SYS_setdomainname,
            libc::SYS_execveat,
            libc::SYS_swapon,
            libc::SYS_swapoff,
            libc::SYS_reboot,
            libc::SYS_acct,
            // What would outlive the script, or be another's to find.
            libc::SYS_shmget,
            libc::SYS_shmat,
            libc::SYS_shmctl,
            libc::SYS_msgget,
            libc::SYS_msgctl,
            libc::SYS_semget,
            libc::SYS_semctl,
            libc::SYS_mq_open,
            libc::SYS_mq_unlink,
            // `statmount`, `listmount` and `open_tree_attr`, which have
            // one number on every processor and no name here yet.
            457,
            458,
            467,
        ];
        #[cfg(target_arch = "x86_64")]
        refused.extend([libc::SYS_kexec_file_load, libc::SYS_modify_ldt]);
        // `kexec_file_load`.
        #[cfg(target_arch = "aarch64")]
        refused.push(294);
        let mut rules: BTreeMap<i64, Vec<SeccompRule>> = refused.into_iter().map(|call| (call, Vec::new())).collect();
        // A new process in a new namespace of any kind.
        let namespaces = [libc::CLONE_NEWNS, libc::CLONE_NEWCGROUP, libc::CLONE_NEWUTS, libc::CLONE_NEWIPC, libc::CLONE_NEWUSER, libc::CLONE_NEWPID, libc::CLONE_NEWNET];
        rules.insert(libc::SYS_clone, namespaces.iter().map(|flag| when(0, SeccompCmpArgLen::Qword, SeccompCmpOp::MaskedEq(*flag as u64), *flag as u64)).collect::<Result<_, _>>()?);
        // Rule 7: what ends it when the launcher is gone is not taken off.
        rules.insert(libc::SYS_prctl, vec![when(0, SeccompCmpArgLen::Dword, SeccompCmpOp::Eq, libc::PR_SET_PDEATHSIG as u64)?]);
        let mut filters = vec![refusing(rules, libc::EPERM, architecture)?];
        // `clone3` hides its flags from a filter, so there is none: a
        // caller told so falls back to `clone`.
        filters.push(refusing(BTreeMap::from([(libc::SYS_clone3, Vec::new())]), libc::ENOSYS, architecture)?);
        // Rule 2: no socket but a Unix one.
        let other = || when(0, SeccompCmpArgLen::Dword, SeccompCmpOp::Ne, libc::AF_UNIX as u64);
        filters.push(refusing(BTreeMap::from([(libc::SYS_socket, vec![other()?]), (libc::SYS_socketpair, vec![other()?])]), libc::EAFNOSUPPORT, architecture)?);
        // The filters above name system calls by their numbers, and on
        // this processor every one of them has a second number, with a
        // bit set, that reaches the same call: any with that bit ends
        // the process.
        #[cfg(target_arch = "x86_64")]
        filters.push(vec![
            // The number of the call.
            sock_filter { code: 0x20, jt: 0, jf: 0, k: 0 },
            // At or above the bit: the next. Below it: the one after.
            sock_filter { code: 0x35, jt: 0, jf: 1, k: 0x4000_0000 },
            sock_filter { code: 0x06, jt: 0, jf: 0, k: libc::SECCOMP_RET_KILL_PROCESS },
            sock_filter { code: 0x06, jt: 0, jf: 0, k: libc::SECCOMP_RET_ALLOW },
        ]);
        Ok(filters)
    }

    /// The confined step: rules 1 and 4 to 7. It returns only where it
    /// failed: otherwise this process is the script's Python.
    pub fn confined(order: &str, alive: &str) -> String {
        match shut(order, alive) {
            Ok(never) => match never {},
            Err(why) => why,
        }
    }

    fn shut(order: &str, alive: &str) -> Result<std::convert::Infallible, String> {
        let order = read(order)?;
        // Rule 7, from the first moment. Changing account takes it off,
        // and it is put on again there.
        set_pdeathsig(Signal::SIGKILL).map_err(failed("the script could not be tied to the launcher"))?;
        // The launcher's pipe, opened while it still may be: see below.
        let mut living = std::fs::OpenOptions::new().read(true).custom_flags(libc::O_NONBLOCK).open(format!("/proc/self/fd/{alive}")).map_err(|error| format!("the launcher could not be looked for: {error}"))?;
        SigSet::all().thread_unblock().map_err(failed("the signals could not be let through"))?;
        // A session of its own: the server's is not one it may signal.
        let _ = setsid();
        // Where memory runs out, the script is what the kernel ends.
        std::fs::write("/proc/self/oom_score_adj", "1000").map_err(|error| format!("the script could not be marked to be ended first: {error}"))?;
        setrlimit(Resource::RLIMIT_CORE, 0, 0).map_err(failed("the limits could not be set"))?;
        setrlimit(Resource::RLIMIT_FSIZE, order.largest_file, order.largest_file).map_err(failed("the limits could not be set"))?;
        setrlimit(Resource::RLIMIT_NOFILE, OPEN, OPEN).map_err(failed("the limits could not be set"))?;
        std::env::set_current_dir(&order.directory).map_err(|error| format!("{} could not be entered: {error}", order.directory.display()))?;
        // Rule 4: nothing is gained by running a program, from here on.
        set_no_new_privs().map_err(failed("new privileges could not be refused"))?;
        // Rule 5.
        landlocked(&order)?;
        // Rule 4: the account, with no group but its own.
        let (user, group) = (Uid::from_raw(order.account.0), Gid::from_raw(order.account.1));
        if user.is_root() || group.as_raw() == 0 {
            return Err("a script is not run as root".to_string());
        }
        setgroups(&[]).map_err(failed("the groups could not be left"))?;
        setresgid(group, group, group).map_err(failed("the group could not be taken"))?;
        setresuid(user, user, user).map_err(failed("the account could not be taken"))?;
        if setresuid(Uid::from_raw(0), Uid::from_raw(0), Uid::from_raw(0)).is_ok() {
            return Err("the account could be left again".to_string());
        }
        // Rule 7, again, and then that the launcher is still there: its
        // end of the pipe is open for as long as it lives, and with it
        // gone there is nothing to read and no one to write.
        set_pdeathsig(Signal::SIGKILL).map_err(failed("the script could not be tied to the launcher"))?;
        match living.read(&mut [0]) {
            Err(error) if error.kind() == std::io::ErrorKind::WouldBlock => {}
            _ => return Err("the launcher is gone".to_string()),
        }
        drop(living);
        // Rule 6, last: what it refuses is what was needed above.
        for filter in filters()? {
            seccompiler::apply_filter(&filter).map_err(|error| format!("seccomp could not be put on: {error}"))?;
        }
        let error = Command::new(&order.program).args(&order.arguments).env_clear().envs(order.environment.iter().map(|(name, value)| (name, value))).exec();
        Err(format!("{} could not be run: {error}", order.program.display()))
    }
}

/// What confines a script, tried for real: run with
/// `SORCERER_TEST_CONFINED` set to the path of this program as it is
/// built, by root in a container made as the provider makes the
/// tool's, which is what `scripts/linux-check.sh` does. Without it,
/// nothing is tested here.
#[cfg(all(test, target_os = "linux"))]
mod tests {
    use std::io::{BufRead as _, BufReader, Read as _};
    use std::path::{Path, PathBuf};
    use std::process::{Command, Stdio};
    use std::sync::atomic::{AtomicU32, Ordering};
    use std::time::{Duration, Instant};

    use super::Order;
    use crate::UNCONFINED;
    use crate::state::ACCOUNT;

    static NUMBERED: AtomicU32 = AtomicU32::new(0);

    /// A home of a moment: the script's folder and its temporary one,
    /// both the account's, and the script itself, root's.
    fn order(launcher: &str, script: &str) -> (PathBuf, Order) {
        let home = PathBuf::from(format!("/tmp/sorcerer-confined-{}-{}", std::process::id(), NUMBERED.fetch_add(1, Ordering::Relaxed)));
        let (files, temporary, scripts) = (home.join("files"), home.join("tmp"), home.join("script"));
        for folder in [&files, &temporary, &scripts] {
            std::fs::create_dir_all(folder).expect("a folder");
        }
        for folder in [&files, &temporary] {
            std::os::unix::fs::chown(folder, Some(ACCOUNT.0), Some(ACCOUNT.1)).expect("given");
        }
        std::fs::write(scripts.join("s.py"), script).expect("written");
        let python = std::fs::canonicalize("/usr/bin/python3").expect("a Python");
        let loader = PathBuf::from(format!("/lib/ld-musl-{}.so.1", std::env::consts::ARCH));
        let order = Order {
            program: python.clone(),
            arguments: ["-I", "-B", "-u", "-X", "utf8"].iter().map(|flag| flag.to_string()).chain([scripts.join("s.py").display().to_string(), launcher.to_string()]).collect(),
            environment: vec![("HOME".to_string(), files.display().to_string()), ("TMPDIR".to_string(), temporary.display().to_string()), ("PATH".to_string(), "/usr/bin:/bin".to_string())],
            directory: files.clone(),
            account: ACCOUNT,
            read: vec![PathBuf::from("/usr/lib"), PathBuf::from("/lib"), scripts],
            execute: vec![python, loader],
            write: vec![files, temporary, PathBuf::from("/dev/shm")],
            largest_file: 1024 * 1024,
        };
        (home, order)
    }

    /// Run the launcher with `order` to its end: how it ended, and
    /// everything it wrote.
    fn run(launcher: &str, order: &Order) -> (Option<i32>, String) {
        let ended = Command::new(launcher).arg("--launch").arg(serde_json::to_string(order).expect("JSON")).stdin(Stdio::null()).output().expect("the launcher runs");
        (ended.status.code(), format!("{}{}", String::from_utf8_lossy(&ended.stdout), String::from_utf8_lossy(&ended.stderr)))
    }

    /// What a script that is shut in tries, and what it must find.
    const TRIED: &str = r#"
import ctypes, multiprocessing, os, platform, signal, socket, subprocess, sys, tempfile

def refused(what, attempt, *errors):
    try:
        attempt()
    except errors or (PermissionError,):
        return
    except Exception as error:
        raise AssertionError("%s failed, but with %r" % (what, error))
    raise AssertionError("%s was not refused" % what)

# Who it is: the account, with no group but its own.
assert (os.getuid(), os.geteuid(), os.getgid(), os.getegid()) == (61234,) * 4, (os.getuid(), os.getgid())
assert os.getgroups() == [], os.getgroups()
refused("becoming root", lambda: os.setuid(0))
for process in (1, os.getppid()):
    for sent in (0, signal.SIGKILL):
        refused("signalling the process %d" % process, lambda: os.kill(process, sent))
# Every process it may: none is there but itself, and the launcher lives.
try:
    os.kill(-1, signal.SIGKILL)
except ProcessLookupError:
    pass

# What it may not read: the container's own files, the processes, and
# this tool's program.
for path in ("/etc/shadow", "/etc/passwd", "/proc/1/environ", "/proc/self/status", "/bin/busybox", sys.argv[1]):
    refused("reading " + path, lambda: open(path, "rb").read(1))
for path in ("/", "/proc", "/tmp", "/etc", "/dev", "/usr/bin"):
    refused("listing " + path, lambda: os.listdir(path))
os.listdir("/usr/lib")

# Where it may not write, and where it may.
here = os.path.dirname(os.path.abspath(sys.argv[0]))
for path in ("/tmp/x", "/usr/lib/x", "/x", here + "/x", "/dev/x", os.path.join(os.getcwd(), "..", "x")):
    refused("writing " + path, lambda: open(path, "w"))
refused("writing over the script", lambda: open(sys.argv[0], "a"))
with open("kept.txt", "w") as kept:
    kept.write("kept")
os.mkdir("folder")
os.symlink("/etc/shadow", "link")
refused("reading through a link", lambda: open("link").read())
with tempfile.NamedTemporaryFile() as scratch:
    scratch.write(b"x")
refused("a file larger than it may make", lambda: open("large.bin", "wb").write(b"x" * (2 * 1024 * 1024)), OSError)
os.remove("large.bin")
open("/dev/null", "w").write("x")
assert len(os.urandom(8)) == 8

# No network, of any kind.
for family in (socket.AF_INET, socket.AF_INET6, socket.AF_NETLINK, socket.AF_PACKET):
    refused("a socket of family %d" % family, lambda: socket.socket(family, socket.SOCK_DGRAM), OSError)
one, other = socket.socketpair()
one.send(b"x")
assert other.recv(1) == b"x"

# No program but Python.
assert os.system("id") != 0
refused("running the shell", lambda: subprocess.run(["/bin/sh", "-c", "id"]))
loader = "/lib/ld-musl-%s.so.1" % platform.machine()
assert subprocess.run([loader, "/bin/busybox", "id"], capture_output=True).returncode != 0
assert subprocess.run([sys.executable, "-I", "-c", "print(6 * 7)"], capture_output=True, text=True).stdout.strip() == "42"

# What the kernel refuses it.
libc = ctypes.CDLL(None, use_errno=True)
def call(what, function, *arguments):
    ctypes.set_errno(0)
    answer = function(*arguments)
    assert answer == -1 and ctypes.get_errno() == 1, "%s answered %d with the error %d" % (what, answer, ctypes.get_errno())
call("a user namespace", libc.unshare, 0x10000000)
call("a mount namespace", libc.unshare, 0x00020000)
call("a mount", libc.mount, b"none", b"/tmp", b"tmpfs", 0, None)
call("tracing", libc.ptrace, 0, 0, 0, 0)
call("shared memory that stays", libc.shmget, 0, 4096, 0o1600)
call("messages that stay", libc.msgget, 0, 0o1600)
call("leaving the launcher", libc.prctl, 1, 0, 0, 0, 0)
if hasattr(os, "unshare"):
    refused("a user namespace", lambda: os.unshare(os.CLONE_NEWUSER))
if platform.machine() == "x86_64":
    second = subprocess.run([sys.executable, "-I", "-c", "import ctypes; ctypes.CDLL(None).syscall(0x40000000 + 39)"], capture_output=True)
    assert second.returncode == -signal.SIGSYS, second.returncode

# What it needs works: a process of its own, with a lock.
def double(number):
    return number * 2
context = multiprocessing.get_context("fork")
lock = context.Lock()
with lock, context.Pool(2) as pool:
    assert pool.map(double, [1, 2, 3]) == [2, 4, 6]

print("ALL OK")
"#;

    #[test]
    fn a_script_reaches_nothing_but_what_it_is_given() {
        let Ok(launcher) = std::env::var("SORCERER_TEST_CONFINED") else { return };
        let (home, order) = order(&launcher, TRIED);
        let (code, said) = run(&launcher, &order);
        assert_eq!((code, said.trim_end().ends_with("ALL OK")), (Some(0), true), "{said}");
        // What it wrote is where it may write, and is the account's.
        use std::os::unix::fs::MetadataExt as _;
        let kept = std::fs::metadata(home.join("files").join("kept.txt")).expect("kept");
        assert_eq!((kept.uid(), kept.gid()), ACCOUNT);
        assert!(!Path::new("/tmp/x").exists() && !home.join("x").exists());
        std::fs::remove_dir_all(&home).expect("removed");
    }

    #[test]
    fn a_script_that_fails_says_so_and_one_that_cannot_be_confined_is_not_run() {
        let Ok(launcher) = std::env::var("SORCERER_TEST_CONFINED") else { return };
        // Its exit code is the launcher's, and so is a signal that ends it.
        let (home, order) = order(&launcher, "import sys\nprint('out')\nprint('err', file=sys.stderr)\nsys.exit(7)\n");
        let (code, said) = run(&launcher, &order);
        assert_eq!((code, said.as_str()), (Some(7), "out\nerr\n"));
        std::fs::remove_dir_all(&home).expect("removed");
        let (home, order) = self::order(&launcher, "import ctypes\nctypes.string_at(0)\n");
        let (code, _) = run(&launcher, &order);
        assert_eq!(code, Some(128 + 11), "a script that a signal ended");
        // Rule 1: a path that is not there, and root, are no order to run.
        let ran = home.join("files").join("ran.txt");
        let script = format!("open({:?}, 'w').write('ran')\n", ran.display().to_string());
        for spoil in [(|order: &mut Order| order.write.push(PathBuf::from("/nowhere/at/all"))) as fn(&mut Order), |order| order.account = (0, 0), |order| order.account = (ACCOUNT.0, 0)] {
            let (other, mut order) = self::order(&launcher, &script);
            spoil(&mut order);
            let (code, said) = run(&launcher, &order);
            assert_eq!(code, Some(UNCONFINED), "{said}");
            assert!(said.contains("was not run") && !ran.exists(), "{said}");
            std::fs::remove_dir_all(&other).expect("removed");
        }
        std::fs::remove_dir_all(&home).expect("removed");
    }

    /// A script that leaves a process behind, apart from it in every way
    /// it can be, which writes a file later.
    const LEFT: &str = r#"
import os, sys, time
if os.fork() == 0:
    os.setsid()
    if os.fork() == 0:
        time.sleep(2)
        open("late.txt", "w").write("late")
    os._exit(0)
print("started", flush=True)
time.sleep(600)
"#;

    #[test]
    fn nothing_of_a_script_outlives_it() {
        let Ok(launcher) = std::env::var("SORCERER_TEST_CONFINED") else { return };
        // Told to end, and killed: either way every process of the script
        // is gone, of a killed one once the rest is ended.
        for told in [true, false] {
            let (home, order) = order(&launcher, LEFT);
            let mut script = Command::new(&launcher).arg("--launch").arg(serde_json::to_string(&order).expect("JSON")).stdin(Stdio::null()).stdout(Stdio::piped()).spawn().expect("the launcher runs");
            let mut said = BufReader::new(script.stdout.take().expect("its output"));
            let mut line = String::new();
            said.read_line(&mut line).expect("read");
            assert_eq!(line, "started\n");
            let began = Instant::now();
            match told {
                true => nix::sys::signal::kill(nix::unistd::Pid::from_raw(script.id() as i32), nix::sys::signal::Signal::SIGTERM).expect("told"),
                false => script.kill().expect("killed"),
            }
            let ended = script.wait().expect("ended");
            if !told {
                assert!(Command::new(&launcher).arg("--end").arg(ACCOUNT.0.to_string()).status().expect("run").success());
            }
            // Told, it says its script was killed; killed, it says nothing.
            assert_eq!(ended.code(), told.then_some(128 + 9), "{ended:?}");
            assert!(began.elapsed() < Duration::from_secs(2), "{:?}", began.elapsed());
            assert!(!std::fs::read_dir("/proc").expect("listed").flatten().any(|process| std::fs::read_to_string(process.path().join("status")).is_ok_and(|status| status.contains(&format!("Uid:\t{}", ACCOUNT.0)) && !status.contains("State:\tZ"))), "told: {told}");
            // Its output is closed: nothing of it holds the pipe.
            let mut rest = String::new();
            said.read_to_string(&mut rest).expect("read");
            std::thread::sleep(Duration::from_secs(3));
            assert!(!home.join("files").join("late.txt").exists(), "a process of the script outlived it (told: {told})");
            std::fs::remove_dir_all(&home).expect("removed");
        }
    }

    /// A script that starts processes as fast as it can, each apart from
    /// the one before it, and tries to kill whatever waits for it.
    const MANY: &str = r#"
import os, signal, time
print("started", flush=True)
until = time.time() + 20
while time.time() < until:
    try:
        os.kill(os.getppid(), signal.SIGKILL)
    except OSError:
        pass
    try:
        if os.fork() == 0:
            os.setsid()
    except OSError:
        time.sleep(0.001)
"#;

    /// Run in a container that may have few processes, as the check's is:
    /// one that may have many is one this fills.
    #[test]
    fn a_script_that_starts_processes_without_end_is_ended() {
        let Ok(launcher) = std::env::var("SORCERER_TEST_CONFINED") else { return };
        let (home, order) = order(&launcher, MANY);
        let mut script = Command::new(&launcher).arg("--launch").arg(serde_json::to_string(&order).expect("JSON")).stdin(Stdio::null()).stdout(Stdio::piped()).spawn().expect("the launcher runs");
        let mut said = BufReader::new(script.stdout.take().expect("its output"));
        said.read_line(&mut String::new()).expect("read");
        std::thread::sleep(Duration::from_secs(1));
        nix::sys::signal::kill(nix::unistd::Pid::from_raw(script.id() as i32), nix::sys::signal::Signal::SIGTERM).expect("told");
        script.wait().expect("ended");
        said.read_to_string(&mut String::new()).expect("its output is closed");
        std::fs::remove_dir_all(&home).expect("removed");
    }
}
