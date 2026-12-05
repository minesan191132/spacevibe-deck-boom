//! Everything a pane runs, and the two ways it is ended on Windows.
//!
//! A Job object with kill-on-close holds the shell and what it starts: its
//! handle is the host's alone, so the tree also dies if the host does. It is
//! not the whole story. A child of PowerShell's `Start-Process` was observed
//! outside the job with the shell still its parent, so a kill also walks the
//! parent links, as the `taskkill /T` Electron runs does.

#[cfg(not(windows))]
use portable_pty::Child;

#[cfg(windows)]
pub use windows::Tree;

#[cfg(windows)]
mod windows {
    use std::collections::HashSet;
    use std::io::{Error, Result};
    use std::os::windows::io::{AsRawHandle, FromRawHandle, OwnedHandle};

    use portable_pty::Child;
    use windows_sys::Win32::Foundation::{FILETIME, INVALID_HANDLE_VALUE};
    use windows_sys::Win32::System::Diagnostics::ToolHelp::{
        CreateToolhelp32Snapshot, Process32FirstW, Process32NextW, PROCESSENTRY32W,
        TH32CS_SNAPPROCESS,
    };
    use windows_sys::Win32::System::JobObjects::{
        AssignProcessToJobObject, CreateJobObjectW, JobObjectExtendedLimitInformation,
        SetInformationJobObject, TerminateJobObject, JOBOBJECT_EXTENDED_LIMIT_INFORMATION,
        JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE,
    };
    use windows_sys::Win32::System::Threading::{
        GetProcessTimes, OpenProcess, TerminateProcess, PROCESS_QUERY_LIMITED_INFORMATION,
        PROCESS_TERMINATE,
    };

    /// Pids Windows reserves: 0 is System Idle, 4 is System.
    const LOWEST_KILLABLE_PID: u32 = 4;

    pub struct Tree {
        job: OwnedHandle,
        shell: u32,
    }

    impl Tree {
        pub fn of(child: &dyn Child) -> Result<Tree> {
            let (Some(process), Some(shell)) = (child.as_raw_handle(), child.process_id()) else {
                return Err(Error::other("the shell has no process handle"));
            };
            // SAFETY: no attributes and no name; a null result is checked.
            let raw = unsafe { CreateJobObjectW(std::ptr::null(), std::ptr::null()) };
            if raw.is_null() {
                return Err(Error::last_os_error());
            }
            // SAFETY: a handle just created and owned by nobody else.
            let job = unsafe { OwnedHandle::from_raw_handle(raw) };
            let mut limits = JOBOBJECT_EXTENDED_LIMIT_INFORMATION::default();
            limits.BasicLimitInformation.LimitFlags = JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE;
            // SAFETY: `limits` outlives the call and its size is passed with it.
            let limited = unsafe {
                SetInformationJobObject(
                    job.as_raw_handle(),
                    JobObjectExtendedLimitInformation,
                    std::ptr::from_ref(&limits).cast(),
                    std::mem::size_of_val(&limits) as u32,
                )
            };
            // SAFETY: both handles are live for the call.
            if limited == 0
                || unsafe { AssignProcessToJobObject(job.as_raw_handle(), process) } == 0
            {
                return Err(Error::last_os_error());
            }
            Ok(Tree { job, shell })
        }

        pub fn terminate(&mut self) {
            // Found while their parents are still alive to link them.
            let descendants = descendants(self.shell);
            // SAFETY: the job handle is owned by `self`.
            if unsafe { TerminateJobObject(self.job.as_raw_handle(), 1) } == 0 {
                eprintln!(
                    "Deck: could not end a pane's processes: {}",
                    Error::last_os_error()
                );
            }
            for process in descendants {
                // SAFETY: an open handle; failure means it has exited.
                unsafe { TerminateProcess(process.as_raw_handle(), 1) };
            }
        }
    }

    fn open(pid: u32) -> Option<OwnedHandle> {
        // SAFETY: a null result is checked; the handle is owned at once.
        unsafe {
            let raw = OpenProcess(
                PROCESS_TERMINATE | PROCESS_QUERY_LIMITED_INFORMATION,
                0,
                pid,
            );
            (!raw.is_null()).then(|| OwnedHandle::from_raw_handle(raw))
        }
    }

    fn created(process: &OwnedHandle) -> Option<u64> {
        let mut times = [FILETIME::default(); 4];
        let [creation, exit, kernel, user] = &mut times;
        // SAFETY: four writable FILETIMEs and a live handle.
        let read =
            unsafe { GetProcessTimes(process.as_raw_handle(), creation, exit, kernel, user) };
        (read != 0)
            .then(|| u64::from(creation.dwHighDateTime) << 32 | u64::from(creation.dwLowDateTime))
    }

    /// `(pid, parent pid)` of every process.
    fn process_table() -> Vec<(u32, u32)> {
        let mut rows = Vec::new();
        // SAFETY: the snapshot handle is checked and owned; `entry` carries its
        // size as the API requires.
        unsafe {
            let raw = CreateToolhelp32Snapshot(TH32CS_SNAPPROCESS, 0);
            if raw == INVALID_HANDLE_VALUE {
                return rows;
            }
            let snapshot = OwnedHandle::from_raw_handle(raw);
            let mut entry = PROCESSENTRY32W {
                dwSize: std::mem::size_of::<PROCESSENTRY32W>() as u32,
                ..Default::default()
            };
            let mut more = Process32FirstW(snapshot.as_raw_handle(), &mut entry);
            while more != 0 {
                rows.push((entry.th32ProcessID, entry.th32ParentProcessID));
                more = Process32NextW(snapshot.as_raw_handle(), &mut entry);
            }
        }
        rows
    }

    /// Every process below `root`, as open handles. A process older than its
    /// supposed parent holds a recycled pid and is nobody's child here
    /// (`collectDescendants` of `windows.ts`).
    fn descendants(root: u32) -> Vec<OwnedHandle> {
        let table = process_table();
        let mut found = Vec::new();
        let mut seen = HashSet::from([root, std::process::id()]);
        let Some(born) = open(root).as_ref().and_then(created) else {
            return found;
        };
        let mut parents = vec![(root, born)];
        while let Some((parent, parent_born)) = parents.pop() {
            for &(pid, ppid) in &table {
                if ppid != parent || pid <= LOWEST_KILLABLE_PID || seen.contains(&pid) {
                    continue;
                }
                let Some(process) = open(pid) else { continue };
                let Some(born) = created(&process).filter(|born| *born >= parent_born) else {
                    continue;
                };
                seen.insert(pid);
                parents.push((pid, born));
                found.push(process);
            }
        }
        found
    }
}

/// Elsewhere the PTY's own killer is all there is until process groups arrive
/// with the macOS host.
#[cfg(not(windows))]
pub struct Tree(Box<dyn portable_pty::ChildKiller + Send + Sync>);

#[cfg(not(windows))]
impl Tree {
    pub fn of(child: &dyn Child) -> std::io::Result<Tree> {
        Ok(Tree(child.clone_killer()))
    }

    pub fn terminate(&mut self) {
        let _ = self.0.kill();
    }
}
