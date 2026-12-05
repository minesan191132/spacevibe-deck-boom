//! The Windows pseudoconsole, opened the way `node-pty` opens it for Electron:
//! no creation flags, which is what the renderer's `windowsPty` hint assumes.
//!
//! Calling kernel32 here instead of going through `portable-pty` is deliberate:
//! that crate asks for other flags and loads `conpty.dll` by bare name, from
//! wherever the DLL search finds one.

use std::ffi::{c_void, OsStr, OsString};
use std::fs::File;
use std::io::{Error, ErrorKind, Read, Result, Write};
use std::os::windows::ffi::OsStrExt;
use std::os::windows::io::{AsHandle, AsRawHandle, FromRawHandle, OwnedHandle};

use windows_sys::Win32::Foundation::{HANDLE, INVALID_HANDLE_VALUE};
use windows_sys::Win32::System::Console::{
    ClosePseudoConsole, CreatePseudoConsole, ResizePseudoConsole, COORD, HPCON,
};
use windows_sys::Win32::System::Pipes::CreatePipe;
use windows_sys::Win32::System::Threading::{
    CreateProcessW, DeleteProcThreadAttributeList, GetExitCodeProcess,
    InitializeProcThreadAttributeList, ResumeThread, TerminateProcess, UpdateProcThreadAttribute,
    WaitForSingleObject, CREATE_SUSPENDED, CREATE_UNICODE_ENVIRONMENT,
    EXTENDED_STARTUPINFO_PRESENT, INFINITE, LPPROC_THREAD_ATTRIBUTE_LIST, PROCESS_INFORMATION,
    PROC_THREAD_ATTRIBUTE_PSEUDOCONSOLE, STARTF_USESTDHANDLES, STARTUPINFOEXW,
};

use super::shell::ShellCommand;
pub use super::tree::Tree;

/// A running shell and the ends of its pseudoconsole. Declared in the order
/// they must drop: `ClosePseudoConsole` waits for its output to be taken or
/// refused, so the reading end goes first.
pub struct Spawned {
    pub reader: Box<dyn Read + Send>,
    pub writer: Box<dyn Write + Send>,
    pub console: Console,
    pub process: Process,
    pub tree: Tree,
}

pub struct Console(HPCON);

impl Console {
    fn open(cols: u16, rows: u16, input: &OwnedHandle, output: &OwnedHandle) -> Result<Console> {
        let mut console: HPCON = Default::default();
        // SAFETY: both pipe ends are live and `console` receives the result.
        let status = unsafe {
            CreatePseudoConsole(
                size(cols, rows),
                input.as_raw_handle(),
                output.as_raw_handle(),
                0,
                &mut console,
            )
        };
        if status < 0 {
            return Err(Error::other(format!(
                "CreatePseudoConsole failed with {status:#010x}"
            )));
        }
        Ok(Console(console))
    }

    pub fn resize(&self, cols: u16, rows: u16) -> Result<()> {
        // SAFETY: the console is open until `self` drops.
        let status = unsafe { ResizePseudoConsole(self.0, size(cols, rows)) };
        if status < 0 {
            return Err(Error::other(format!(
                "ResizePseudoConsole failed with {status:#010x}"
            )));
        }
        Ok(())
    }
}

impl Drop for Console {
    fn drop(&mut self) {
        // SAFETY: opened by `open` and closed only here.
        unsafe { ClosePseudoConsole(self.0) };
    }
}

fn size(cols: u16, rows: u16) -> COORD {
    // The channel layer bounds both to `i16::MAX`.
    COORD {
        X: cols.min(i16::MAX as u16) as i16,
        Y: rows.min(i16::MAX as u16) as i16,
    }
}

pub struct Process {
    handle: OwnedHandle,
    pid: u32,
}

impl Process {
    pub fn pid(&self) -> u32 {
        self.pid
    }

    /// Block until the shell exits and answer its code.
    pub fn wait(&mut self) -> Option<u32> {
        let mut code = 0;
        // SAFETY: the handle is owned by `self`; `code` is writable.
        unsafe {
            WaitForSingleObject(self.handle.as_raw_handle(), INFINITE);
            (GetExitCodeProcess(self.handle.as_raw_handle(), &mut code) != 0).then_some(code)
        }
    }
}

/// An anonymous pipe, `(read, write)`, neither end inheritable.
fn pipe() -> Result<(OwnedHandle, OwnedHandle)> {
    let mut read: HANDLE = std::ptr::null_mut();
    let mut write: HANDLE = std::ptr::null_mut();
    // SAFETY: two writable handles; default security, default size.
    if unsafe { CreatePipe(&mut read, &mut write, std::ptr::null(), 0) } == 0 {
        return Err(Error::last_os_error());
    }
    // SAFETY: both were just created and are owned by nobody else.
    unsafe {
        Ok((
            OwnedHandle::from_raw_handle(read),
            OwnedHandle::from_raw_handle(write),
        ))
    }
}

/// The one-entry attribute list that puts a new process on a pseudoconsole.
struct Attributes(Vec<usize>);

impl Attributes {
    fn for_console(console: &Console) -> Result<Attributes> {
        let mut bytes = 0;
        // SAFETY: the sizing call; it fails by design and sets `bytes`.
        unsafe { InitializeProcThreadAttributeList(std::ptr::null_mut(), 1, 0, &mut bytes) };
        let mut buffer = vec![0usize; bytes.div_ceil(std::mem::size_of::<usize>())];
        // SAFETY: the buffer is at least `bytes` long and pointer aligned.
        if unsafe {
            InitializeProcThreadAttributeList(buffer.as_mut_ptr().cast(), 1, 0, &mut bytes)
        } == 0
        {
            return Err(Error::last_os_error());
        }
        let mut attributes = Attributes(buffer);
        // SAFETY: an initialised list; the attribute's value is the console
        // handle itself, as the API wants it.
        if unsafe {
            UpdateProcThreadAttribute(
                attributes.list(),
                0,
                PROC_THREAD_ATTRIBUTE_PSEUDOCONSOLE as usize,
                console.0 as *const c_void,
                std::mem::size_of::<HPCON>(),
                std::ptr::null_mut(),
                std::ptr::null(),
            )
        } == 0
        {
            return Err(Error::last_os_error());
        }
        Ok(attributes)
    }

    fn list(&mut self) -> LPPROC_THREAD_ATTRIBUTE_LIST {
        self.0.as_mut_ptr().cast()
    }
}

impl Drop for Attributes {
    fn drop(&mut self) {
        // SAFETY: initialised by `for_console`.
        unsafe { DeleteProcThreadAttributeList(self.list()) };
    }
}

/// `text` as a NUL-terminated wide string; an embedded NUL would truncate it.
fn wide(text: &OsStr) -> Result<Vec<u16>> {
    let mut units: Vec<u16> = text.encode_wide().collect();
    if units.contains(&0) {
        return Err(Error::new(ErrorKind::InvalidInput, "a NUL in a command"));
    }
    units.push(0);
    Ok(units)
}

/// Append one argument so the C runtime reads it back unchanged (the rules of
/// `std::process::Command`).
fn quote(line: &mut Vec<u16>, argument: &OsStr) {
    const QUOTE: u16 = b'"' as u16;
    const BACKSLASH: u16 = b'\\' as u16;
    let units: Vec<u16> = argument.encode_wide().collect();
    let quoted = units.is_empty()
        || units
            .iter()
            .any(|unit| b" \t\n\r\"".iter().any(|byte| u16::from(*byte) == *unit));
    if !quoted {
        line.extend(units);
        return;
    }
    line.push(QUOTE);
    let mut backslashes = 0;
    for unit in units {
        if unit == BACKSLASH {
            backslashes += 1;
        } else {
            // Backslashes are literal except before a quote, where each one
            // and the quote itself need escaping.
            if unit == QUOTE {
                line.extend(std::iter::repeat_n(BACKSLASH, backslashes + 1));
            }
            backslashes = 0;
        }
        line.push(unit);
    }
    // The same before the closing quote.
    line.extend(std::iter::repeat_n(BACKSLASH, backslashes));
    line.push(QUOTE);
}

fn command_line(program: &OsStr, arguments: &[OsString]) -> Result<Vec<u16>> {
    // The program name has rules of its own: quoted whole, nothing escaped.
    let mut line = vec![u16::from(b'"')];
    line.extend(program.encode_wide());
    line.push(u16::from(b'"'));
    for argument in arguments {
        line.push(u16::from(b' '));
        quote(&mut line, argument);
    }
    if line.contains(&0) {
        return Err(Error::new(ErrorKind::InvalidInput, "a NUL in a command"));
    }
    line.push(0);
    Ok(line)
}

/// `name=value` strings, sorted by name without case as Windows keeps them,
/// closed by an empty one.
fn environment_block(variables: &[(OsString, OsString)]) -> Result<Vec<u16>> {
    let mut sorted: Vec<_> = variables.iter().collect();
    sorted.sort_by_cached_key(|(name, _)| name.to_string_lossy().to_uppercase());
    let mut block = Vec::new();
    for (name, value) in sorted {
        let mut entry = name.clone();
        entry.push("=");
        entry.push(value);
        block.extend(wide(&entry)?);
    }
    if block.is_empty() {
        block.push(0);
    }
    block.push(0);
    Ok(block)
}

/// Start `command` on a new pseudoconsole. The shell is created suspended and
/// runs only once its job holds it, so nothing it starts can slip out first.
pub fn spawn(command: &ShellCommand, cols: u16, rows: u16) -> Result<Spawned> {
    let program = wide(command.program.as_os_str())?;
    let mut line = command_line(command.program.as_os_str(), &command.args)?;
    let environment = environment_block(&command.env)?;
    let directory = wide(OsStr::new(&command.cwd))?;

    let (console_input, input) = pipe()?;
    let (output, console_output) = pipe()?;
    let console = Console::open(cols, rows, &console_input, &console_output)?;
    // The pseudoconsole holds its own copies; ours would keep the output from
    // ever ending.
    drop((console_input, console_output));
    // Declared after `console`, so a failure below refuses the output before
    // the console is closed.
    let output = File::from(output);

    let mut attributes = Attributes::for_console(&console)?;
    let mut startup = STARTUPINFOEXW::default();
    startup.StartupInfo.cb = std::mem::size_of::<STARTUPINFOEXW>() as u32;
    // Named and invalid: otherwise a host whose own output is redirected hands
    // that redirection to the shell instead of the pseudoconsole.
    startup.StartupInfo.dwFlags = STARTF_USESTDHANDLES;
    startup.StartupInfo.hStdInput = INVALID_HANDLE_VALUE;
    startup.StartupInfo.hStdOutput = INVALID_HANDLE_VALUE;
    startup.StartupInfo.hStdError = INVALID_HANDLE_VALUE;
    startup.lpAttributeList = attributes.list();
    let mut created = PROCESS_INFORMATION::default();
    // SAFETY: every string is NUL terminated and outlives the call, `line` is
    // writable as the API requires, and no handle is inherited.
    let ok = unsafe {
        CreateProcessW(
            program.as_ptr(),
            line.as_mut_ptr(),
            std::ptr::null(),
            std::ptr::null(),
            0,
            EXTENDED_STARTUPINFO_PRESENT | CREATE_UNICODE_ENVIRONMENT | CREATE_SUSPENDED,
            environment.as_ptr().cast(),
            directory.as_ptr(),
            &startup.StartupInfo,
            &mut created,
        )
    };
    if ok == 0 {
        return Err(Error::last_os_error());
    }
    // SAFETY: both handles were just returned to this call alone.
    let (handle, thread) = unsafe {
        (
            OwnedHandle::from_raw_handle(created.hProcess),
            OwnedHandle::from_raw_handle(created.hThread),
        )
    };
    let end = |error: Error| {
        // SAFETY: the process handle is live.
        unsafe { TerminateProcess(handle.as_raw_handle(), 1) };
        error
    };
    let tree = Tree::of(handle.as_handle(), created.dwProcessId).map_err(end)?;
    // SAFETY: the primary thread of the suspended process.
    if unsafe { ResumeThread(thread.as_raw_handle()) } == u32::MAX {
        return Err(end(Error::last_os_error()));
    }
    Ok(Spawned {
        reader: Box::new(output),
        writer: Box::new(File::from(input)),
        console,
        process: Process {
            handle,
            pid: created.dwProcessId,
        },
        tree,
    })
}

#[cfg(test)]
mod tests {
    use std::path::PathBuf;

    use super::*;

    fn line(arguments: &[&str]) -> String {
        let arguments: Vec<OsString> = arguments.iter().map(OsString::from).collect();
        let mut units = command_line(OsStr::new(r"C:\a b\sh.exe"), &arguments).unwrap();
        assert_eq!(units.pop(), Some(0));
        String::from_utf16(&units).unwrap()
    }

    #[test]
    fn arguments_are_quoted_for_the_c_runtime() {
        let program = r#""C:\a b\sh.exe""#;
        for (argument, expected) in [
            ("-NoLogo", "-NoLogo"),
            (r"C:\x\", r"C:\x\"),
            ("", r#""""#),
            ("a b", r#""a b""#),
            (r#"a"b"#, r#""a\"b""#),
            (r#"a\"b"#, r#""a\\\"b""#),
            (r"a b\", r#""a b\\""#),
            ("x\ny", "\"x\ny\""),
        ] {
            assert_eq!(
                line(&[argument]),
                format!("{program} {expected}"),
                "{argument:?}"
            );
        }
        assert!(command_line(OsStr::new("s"), &["a\0b".into()]).is_err());
    }

    #[test]
    fn the_environment_block_is_sorted_and_doubly_terminated() {
        let variables = [("b", "2"), ("A", "1"), ("C", "")]
            .map(|(name, value)| (OsString::from(name), OsString::from(value)));
        let block = environment_block(&variables).unwrap();
        assert_eq!(String::from_utf16(&block).unwrap(), "A=1\0b=2\0C=\0\0");
        assert_eq!(environment_block(&[]).unwrap(), [0, 0]);
        assert!(environment_block(&[("a".into(), "\0".into())]).is_err());
    }

    /// The paths a PowerShell 7 can be started from, the Store's execution
    /// alias included: it is a reparse point, not the program.
    fn shells() -> Vec<PathBuf> {
        let alias = std::env::var_os("LOCALAPPDATA")
            .map(|root| PathBuf::from(root).join(r"Microsoft\WindowsApps\pwsh.exe"));
        let inbox = std::env::var_os("SystemRoot").map(|root| {
            PathBuf::from(root).join(r"System32\WindowsPowerShell\v1.0\powershell.exe")
        });
        [alias, inbox]
            .into_iter()
            .flatten()
            .filter(|path| path.symlink_metadata().is_ok())
            .collect()
    }

    #[test]
    fn the_shell_is_in_its_job_before_it_runs() {
        for program in shells() {
            let command = ShellCommand {
                program: program.clone(),
                args: ["-NoLogo", "-NoProfile", "-Command", "Start-Sleep 30"]
                    .map(OsString::from)
                    .to_vec(),
                cwd: std::env::temp_dir().to_string_lossy().into_owned(),
                env: std::env::vars_os().collect(),
            };
            let mut spawned = spawn(&command, 80, 24).unwrap();
            let members = spawned.tree.members();
            assert!(
                members.contains(&spawned.process.pid()),
                "{program:?}: {members:?}"
            );
            let mut reader = std::mem::replace(&mut spawned.reader, Box::new(std::io::empty()));
            let drain = std::thread::spawn(move || {
                let _ = std::io::copy(&mut reader, &mut std::io::sink());
            });
            spawned.tree.terminate();
            spawned.process.wait();
            drop(spawned);
            drain.join().unwrap();
        }
    }
}
