//! A pane's processes on Windows, ended the way Electron ends them: the shell
//! and everything its parent links lead to, as `taskkill /T /F` does.
//!
//! The Job object is only the host's insurance against its own death. While it
//! is armed, a crash or a forced kill of the host closes the last handle and
//! Windows ends the members. Every orderly end releases it first, so what a
//! user left running (a detached program, a daemon) stays running. A member may
//! also break away when it asks to. Some shells never join at all: children of
//! a PowerShell installed from the Store start outside any job of ours.

use std::collections::HashSet;
use std::io::{Error, Result};
use std::os::windows::io::{AsRawHandle, BorrowedHandle, FromRawHandle, OwnedHandle};

use windows_sys::Win32::Foundation::{FILETIME, INVALID_HANDLE_VALUE, WAIT_TIMEOUT};
use windows_sys::Win32::System::Diagnostics::ToolHelp::{
    CreateToolhelp32Snapshot, Process32FirstW, Process32NextW, PROCESSENTRY32W, TH32CS_SNAPPROCESS,
};
use windows_sys::Win32::System::JobObjects::{
    AssignProcessToJobObject, CreateJobObjectW, JobObjectExtendedLimitInformation,
    SetInformationJobObject, JOBOBJECT_EXTENDED_LIMIT_INFORMATION, JOB_OBJECT_LIMIT,
    JOB_OBJECT_LIMIT_BREAKAWAY_OK, JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE,
};
use windows_sys::Win32::System::Threading::{
    GetProcessTimes, OpenProcess, TerminateProcess, WaitForSingleObject,
    PROCESS_QUERY_LIMITED_INFORMATION, PROCESS_TERMINATE,
};

/// Pids Windows reserves: 0 is System Idle, 4 is System.
const LOWEST_KILLABLE_PID: u32 = 4;

/// How often the walk looks again for what was started while it ran.
const WALKS: usize = 3;

pub struct Tree {
    shell: OwnedHandle,
    pid: u32,
    /// `None` when the system gave us none; the walk is then all there is.
    job: Option<OwnedHandle>,
}

impl Tree {
    /// The processes of the shell `process`, which should not be running yet.
    pub fn of(process: BorrowedHandle<'_>, pid: u32) -> Result<Tree> {
        Tree::with_job(process, pid, job_holding(process))
    }

    fn with_job(process: BorrowedHandle<'_>, pid: u32, job: Result<OwnedHandle>) -> Result<Tree> {
        let job = job
            .inspect_err(|error| {
                eprintln!("Deck: a pane has no job object, so a crash would not end it: {error}");
            })
            .ok();
        Ok(Tree {
            shell: process.try_clone_to_owned()?,
            pid,
            job,
        })
    }

    /// End the shell and everything below it. A shell that has already exited
    /// is left alone, and so is what it left behind.
    pub fn terminate(&mut self) {
        // SAFETY: a handle owned by `self`.
        if unsafe { WaitForSingleObject(self.shell.as_raw_handle(), 0) } != WAIT_TIMEOUT {
            return;
        }
        let Some(born) = created(&self.shell) else {
            return;
        };
        let mut seen = HashSet::from([self.pid, std::process::id()]);
        let mut parents = vec![(self.pid, born)];
        // Found while their parents are alive to link them.
        let mut found = descendants(&mut parents, &mut seen);
        for walk in 0..WALKS {
            for process in &found {
                // SAFETY: an open handle; failure means it has exited.
                unsafe { TerminateProcess(process.as_raw_handle(), 1) };
            }
            if walk == 0 {
                // SAFETY: as above.
                unsafe { TerminateProcess(self.shell.as_raw_handle(), 1) };
            }
            found = descendants(&mut parents, &mut seen);
            if found.is_empty() {
                break;
            }
        }
    }

    /// Give the job up without ending its members: the orderly end, after a
    /// kill or the shell's own exit. Dropping a `Tree` without this keeps the
    /// job armed.
    pub fn release(mut self) {
        let Some(job) = self.job.take() else { return };
        if let Err(error) = limit(&job, JOB_OBJECT_LIMIT_BREAKAWAY_OK) {
            // Closing it would end the members, so it is kept until the host
            // exits.
            eprintln!("Deck: could not release a pane's job: {error}");
            std::mem::forget(job);
        }
    }

    /// The pids the job holds.
    #[cfg(test)]
    pub fn members(&self) -> Vec<u32> {
        use windows_sys::Win32::System::JobObjects::{
            JobObjectBasicProcessIdList, QueryInformationJobObject,
        };
        let Some(job) = &self.job else {
            return Vec::new();
        };
        // Two `u32` counts, then the pids, each pointer sized.
        let mut list = [0usize; 65];
        // SAFETY: a writable buffer whose size is passed with it.
        let read = unsafe {
            QueryInformationJobObject(
                job.as_raw_handle(),
                JobObjectBasicProcessIdList,
                list.as_mut_ptr().cast(),
                std::mem::size_of_val(&list) as u32,
                std::ptr::null_mut(),
            )
        };
        assert_ne!(read, 0);
        let count = (list[0] as u64 >> 32) as usize;
        list[1..1 + count].iter().map(|pid| *pid as u32).collect()
    }
}

fn limit(job: &OwnedHandle, flags: JOB_OBJECT_LIMIT) -> Result<()> {
    let mut limits = JOBOBJECT_EXTENDED_LIMIT_INFORMATION::default();
    limits.BasicLimitInformation.LimitFlags = flags;
    // SAFETY: `limits` outlives the call and its size is passed with it.
    let set = unsafe {
        SetInformationJobObject(
            job.as_raw_handle(),
            JobObjectExtendedLimitInformation,
            std::ptr::from_ref(&limits).cast(),
            std::mem::size_of_val(&limits) as u32,
        )
    };
    if set == 0 {
        return Err(Error::last_os_error());
    }
    Ok(())
}

/// An armed job with `process` in it.
fn job_holding(process: BorrowedHandle<'_>) -> Result<OwnedHandle> {
    // SAFETY: no attributes and no name; a null result is checked.
    let raw = unsafe { CreateJobObjectW(std::ptr::null(), std::ptr::null()) };
    if raw.is_null() {
        return Err(Error::last_os_error());
    }
    // SAFETY: a handle just created and owned by nobody else.
    let job = unsafe { OwnedHandle::from_raw_handle(raw) };
    limit(
        &job,
        JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE | JOB_OBJECT_LIMIT_BREAKAWAY_OK,
    )?;
    // SAFETY: both handles are live for the call.
    if unsafe { AssignProcessToJobObject(job.as_raw_handle(), process.as_raw_handle()) } == 0 {
        return Err(Error::last_os_error());
    }
    Ok(job)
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
    let read = unsafe { GetProcessTimes(process.as_raw_handle(), creation, exit, kernel, user) };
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

/// Every process not yet `seen` below one of `parents` (`(pid, creation
/// time)`), as open handles, and added to both. A process older than its
/// supposed parent holds a recycled pid and is nobody's child here
/// (`collectDescendants` of `windows.ts`).
fn descendants(parents: &mut Vec<(u32, u64)>, seen: &mut HashSet<u32>) -> Vec<OwnedHandle> {
    let table = process_table();
    let mut found = Vec::new();
    let mut next = 0;
    while let Some(&(parent, parent_born)) = parents.get(next) {
        next += 1;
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

#[cfg(test)]
mod tests {
    use std::os::windows::io::AsHandle;
    use std::process::{Child, Command, Stdio};
    use std::time::{Duration, Instant};

    use windows_sys::Win32::System::Threading::GetExitCodeProcess;

    use super::*;

    /// `cmd` with a `ping` below it, both quiet and long lived.
    fn family() -> Child {
        Command::new("cmd.exe")
            .args(["/d", "/c", "ping -n 60 127.0.0.1"])
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .spawn()
            .unwrap()
    }

    fn tree_of(child: &Child) -> Tree {
        Tree::of(child.as_handle(), child.id()).unwrap()
    }

    fn child_of(parent: u32) -> OwnedHandle {
        let deadline = Instant::now() + Duration::from_secs(10);
        loop {
            let found = process_table()
                .into_iter()
                .find(|(_, ppid)| *ppid == parent)
                .and_then(|(pid, _)| open(pid));
            if let Some(found) = found {
                return found;
            }
            assert!(Instant::now() < deadline, "no child of {parent}");
            std::thread::sleep(Duration::from_millis(20));
        }
    }

    fn running(process: &OwnedHandle, patience: Duration) -> bool {
        let deadline = Instant::now() + patience;
        loop {
            let mut code = 0;
            // SAFETY: an open handle with query access.
            let read = unsafe { GetExitCodeProcess(process.as_raw_handle(), &mut code) };
            // `STILL_ACTIVE`.
            let alive = read != 0 && code == 259;
            if !alive || Instant::now() >= deadline {
                return alive;
            }
            std::thread::sleep(Duration::from_millis(20));
        }
    }

    fn finish(mut child: Child, grandchild: &OwnedHandle) {
        // SAFETY: an open handle; failure means it has exited.
        unsafe { TerminateProcess(grandchild.as_raw_handle(), 1) };
        let _ = child.kill();
        let _ = child.wait();
    }

    #[test]
    fn a_job_still_armed_when_it_drops_ends_its_members() {
        let mut child = family();
        let tree = tree_of(&child);
        let grandchild = child_of(child.id());
        drop(tree);
        assert!(!running(&grandchild, Duration::from_secs(10)));
        child.wait().unwrap();
    }

    #[test]
    fn a_released_job_leaves_its_members_running() {
        let child = family();
        let tree = tree_of(&child);
        let grandchild = child_of(child.id());
        tree.release();
        std::thread::sleep(Duration::from_millis(300));
        let survived = running(&grandchild, Duration::ZERO);
        finish(child, &grandchild);
        assert!(survived);
    }

    #[test]
    fn without_a_job_a_kill_still_ends_the_family() {
        let mut child = family();
        let refused = Err(Error::other("no job today"));
        let mut tree = Tree::with_job(child.as_handle(), child.id(), refused).unwrap();
        let grandchild = child_of(child.id());
        tree.terminate();
        assert!(!running(&grandchild, Duration::from_secs(10)));
        child.wait().unwrap();
        tree.release();
    }
}
