//! The process table.

use std::panic::{catch_unwind, AssertUnwindSafe};
use std::sync::mpsc::{self, Receiver, Sender};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::{Duration, Instant};

/// One process: the fields `SNAPSHOT_SCRIPT` of `platform/windows.ts` reads.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct Row {
    pub pid: u32,
    pub ppid: u32,
    /// When it started, in microseconds since 1970; 0 when unknown. Only ever
    /// compared with another row's.
    pub created: u64,
    /// The executable's path, or its name when the path cannot be read.
    pub executable: String,
    /// The command line, or `executable` when it cannot be read.
    pub command_line: String,
}

impl Row {
    pub fn new(pid: u32, ppid: u32, created: u64, executable: &str, command_line: &str) -> Row {
        Row {
            pid,
            ppid,
            created,
            executable: executable.to_string(),
            command_line: if command_line.is_empty() {
                executable.to_string()
            } else {
                command_line.to_string()
            },
        }
    }
}

/// How long a caller waits for a reading, as long as Electron lets its
/// PowerShell run.
pub const READ_LIMIT: Duration = Duration::from_secs(8);

/// A whole table, shared by everyone one query answers.
pub type Reading = Result<Arc<Vec<Row>>, String>;

type Then = Box<dyn FnOnce(Reading) + Send>;

/// One caller, answered once: by the query or by the clock, whichever is first.
#[derive(Clone)]
struct Waiter(Arc<Mutex<Option<Then>>>);

impl Waiter {
    fn then(&self) -> MutexGuard<'_, Option<Then>> {
        self.0.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn waiting(&self) -> bool {
        self.then().is_some()
    }

    fn finish(&self, reading: Reading) {
        let then = self.then().take();
        if let Some(then) = then {
            if catch_unwind(AssertUnwindSafe(|| then(reading))).is_err() {
                eprintln!("Deck: answering a process table reading failed in the host");
            }
        }
    }
}

/// The process table, read on one worker thread that owns whatever does the
/// reading. A second thread keeps the time, because a query that hangs holds
/// the worker.
pub struct Table {
    requests: Sender<Waiter>,
    clock: Sender<(Instant, Waiter)>,
    limit: Duration,
}

fn thread(name: &str, run: impl FnOnce() + Send + 'static) {
    // A thread that cannot start drops its queue: without the worker every
    // caller is refused, without the clock a caller waits for the query.
    if let Err(error) = std::thread::Builder::new().name(name.into()).spawn(run) {
        eprintln!("Deck: could not start the {name} thread: {error}");
    }
}

fn failed(reason: &str) -> String {
    format!("Deck: the process table could not be read: {reason}")
}

fn keep_time(waiting: Receiver<(Instant, Waiter)>, limit: Duration) {
    // One limit for all, so they fall due in the order they arrive.
    for (due, waiter) in waiting {
        if waiter.waiting() {
            std::thread::sleep(due.saturating_duration_since(Instant::now()));
            waiter.finish(Err(failed(&format!(
                "it did not answer within {} ms",
                limit.as_millis()
            ))));
        }
    }
}

fn serve(requests: Receiver<Waiter>, mut read: impl FnMut() -> Result<Vec<Row>, String>) {
    while let Ok(first) = requests.recv() {
        // Everyone already waiting shares the query about to start. Whoever
        // asks while it runs waits for the next one: this one may predate what
        // they need to see.
        let mut batch = vec![first];
        batch.extend(requests.try_iter());
        batch.retain(Waiter::waiting);
        if batch.is_empty() {
            continue;
        }
        let reading = catch_unwind(AssertUnwindSafe(&mut read))
            .unwrap_or_else(|_| Err("the reading panicked".into()))
            .and_then(|rows| {
                // An empty table would call every pane `unknown`, which does
                // not block a quit.
                if rows.is_empty() {
                    Err("it came back empty".into())
                } else {
                    Ok(Arc::new(rows))
                }
            })
            .map_err(|reason| failed(&reason));
        for waiter in batch {
            waiter.finish(reading.clone());
        }
    }
}

impl Table {
    /// The machine's table.
    pub fn system() -> Table {
        Table::with_source(READ_LIMIT, system_source)
    }

    /// `make` runs on the worker thread, so what it builds never leaves it.
    pub fn with_source<R>(limit: Duration, make: impl FnOnce() -> R + Send + 'static) -> Table
    where
        R: FnMut() -> Result<Vec<Row>, String>,
    {
        let (requests, queued) = mpsc::channel();
        let (clock, waiting) = mpsc::channel();
        thread("deck-process-table", move || serve(queued, make()));
        thread("deck-process-clock", move || keep_time(waiting, limit));
        Table {
            requests,
            clock,
            limit,
        }
    }

    /// Hand `then` a reading that starts after this call, or the reason there
    /// is none, within the limit. Returns at once.
    pub fn after_now(&self, then: impl FnOnce(Reading) + Send + 'static) {
        let waiter = Waiter(Arc::new(Mutex::new(Some(Box::new(then)))));
        // A clock that is gone leaves the query to answer.
        let _ = self
            .clock
            .send((Instant::now() + self.limit, waiter.clone()));
        if let Err(mpsc::SendError(waiter)) = self.requests.send(waiter) {
            waiter.finish(Err(failed("its thread is gone")));
        }
    }

    /// `after_now`, waited for. Never from a thread that orders calls.
    pub fn read_after_now(&self) -> Reading {
        let (sender, answered) = mpsc::channel();
        self.after_now(move |reading| {
            let _ = sender.send(reading);
        });
        answered
            .recv()
            .unwrap_or_else(|_| Err(failed("nothing answered")))
    }
}

/// WMI's `yyyymmddHHMMSS.ffffff` and its offset from UTC in minutes, as
/// microseconds since 1970.
fn cim_micros(text: &str) -> Option<u64> {
    if text.len() != 25 || !text.is_ascii() || &text[14..15] != "." {
        return None;
    }
    let number = |from: usize, to: usize| {
        let digits = &text[from..to];
        digits
            .bytes()
            .all(|byte| byte.is_ascii_digit())
            .then(|| digits.parse::<i64>().ok())
            .flatten()
    };
    let (year, month, day) = (number(0, 4)?, number(4, 6)?, number(6, 8)?);
    let (hour, minute, second) = (number(8, 10)?, number(10, 12)?, number(12, 14)?);
    let offset = text[21..].parse::<i64>().ok()?;
    // Days since 1970 in the Gregorian calendar, counting years from March so
    // that a leap day ends one.
    let year = year - i64::from(month <= 2);
    let (era, of_era) = (year.div_euclid(400), year.rem_euclid(400));
    let of_year = (153 * ((month + 9) % 12) + 2) / 5 + day - 1;
    let days = era * 146_097 + of_era * 365 + of_era / 4 - of_era / 100 + of_year - 719_468;
    let seconds = days * 86_400 + hour * 3_600 + (minute - offset) * 60 + second;
    u64::try_from(seconds * 1_000_000 + number(15, 21)?).ok()
}

/// `Win32_Process` over WMI. The connection is made on the thread that calls
/// this and stays there (`WMIConnection` is not `Send`). That thread joins no
/// single-threaded apartment, so COM serves it from the multithreaded one.
#[cfg(windows)]
fn system_source() -> impl FnMut() -> Result<Vec<Row>, String> {
    use serde::Deserialize;
    use wmi::WMIConnection;

    #[derive(Deserialize)]
    #[serde(rename_all = "PascalCase")]
    struct Process {
        process_id: Option<u32>,
        parent_process_id: Option<u32>,
        creation_date: Option<String>,
        name: Option<String>,
        executable_path: Option<String>,
        command_line: Option<String>,
    }

    const QUERY: &str = "SELECT ProcessId, ParentProcessId, CreationDate, Name, \
                         ExecutablePath, CommandLine FROM Win32_Process";

    fn row(found: Process) -> Option<Row> {
        let executable = found
            .executable_path
            .filter(|path| !path.is_empty())
            .or(found.name)
            .unwrap_or_default();
        let created = found.creation_date.as_deref().and_then(cim_micros);
        Some(Row::new(
            found.process_id?,
            found.parent_process_id.unwrap_or(0),
            created.unwrap_or(0),
            &executable,
            found.command_line.as_deref().unwrap_or_default(),
        ))
    }

    let mut kept: Option<WMIConnection> = None;
    move || {
        let connection = match kept.take() {
            Some(connection) => connection,
            None => WMIConnection::new().map_err(|error| error.to_string())?,
        };
        // A connection that failed is dropped: the next reading makes another.
        let found: Vec<Process> = connection
            .raw_query(QUERY)
            .map_err(|error| error.to_string())?;
        kept = Some(connection);
        Ok(found.into_iter().filter_map(row).collect())
    }
}

#[cfg(not(windows))]
fn system_source() -> impl FnMut() -> Result<Vec<Row>, String> {
    || Err("this host reads no process table on this platform yet".into())
}

#[cfg(test)]
mod tests {
    use std::sync::atomic::{AtomicUsize, Ordering};

    use super::*;

    const PATIENCE: Duration = Duration::from_secs(10);

    /// A table whose n-th query answers one row with pid n, after `pause(n)`.
    fn counting(limit: Duration, pause: fn(usize) -> u64) -> (Arc<Table>, Arc<AtomicUsize>) {
        let queries = Arc::new(AtomicUsize::new(0));
        let counted = queries.clone();
        let table = Table::with_source(limit, move || {
            move || {
                let n = counted.fetch_add(1, Ordering::SeqCst) + 1;
                std::thread::sleep(Duration::from_millis(pause(n)));
                Ok(vec![Row::new(n as u32, 0, 0, "a.exe", "")])
            }
        });
        (Arc::new(table), queries)
    }

    fn ask(table: &Table) -> Receiver<Reading> {
        let (sender, answered) = mpsc::channel();
        table.after_now(move |reading| {
            let _ = sender.send(reading);
        });
        answered
    }

    fn first_pid(reading: Reading) -> u32 {
        reading.unwrap()[0].pid
    }

    #[test]
    fn requests_queued_before_a_query_starts_share_it() {
        let (table, queries) = counting(PATIENCE, |_| 300);
        let callers: Vec<_> = (0..10)
            .map(|_| {
                let table = table.clone();
                std::thread::spawn(move || table.read_after_now().unwrap())
            })
            .collect();
        for caller in callers {
            caller.join().unwrap();
        }
        let made = queries.load(Ordering::SeqCst);
        assert!((1..=2).contains(&made), "{made}");
    }

    #[test]
    fn a_request_never_gets_a_query_that_began_before_it() {
        let (table, queries) = counting(PATIENCE, |_| 300);
        let early = ask(&table);
        while queries.load(Ordering::SeqCst) == 0 {
            std::thread::sleep(Duration::from_millis(1));
        }
        assert_eq!(first_pid(table.read_after_now()), 2);
        assert_eq!(first_pid(early.recv_timeout(PATIENCE).unwrap()), 1);
    }

    #[test]
    fn a_query_past_the_limit_rejects_and_its_late_result_is_dropped() {
        let (table, queries) = counting(Duration::from_millis(200), |n| match n {
            1 => 900,
            _ => 0,
        });
        let started = Instant::now();
        let stuck = ask(&table);
        let error = stuck.recv_timeout(PATIENCE).unwrap().unwrap_err();
        assert!(error.contains("did not answer"), "{error}");
        assert!(started.elapsed() < Duration::from_millis(800));
        assert!(
            table.read_after_now().is_err(),
            "queued behind the stuck one"
        );
        std::thread::sleep(Duration::from_millis(900));
        assert!(stuck.try_recv().is_err(), "answered once");
        // Nobody was left waiting for the abandoned request: it cost no query.
        assert_eq!(first_pid(table.read_after_now()), 2);
        assert_eq!(queries.load(Ordering::SeqCst), 2);
    }

    #[test]
    fn a_failed_empty_or_panicking_reading_rejects_and_the_next_one_is_made() {
        let table = Table::with_source(PATIENCE, || {
            let mut n = 0;
            move || {
                n += 1;
                match n {
                    1 => Err("no service".to_string()),
                    2 => Ok(Vec::new()),
                    3 => panic!("boom"),
                    _ => Ok(vec![Row::new(1, 0, 0, "a.exe", "")]),
                }
            }
        });
        assert!(table.read_after_now().unwrap_err().ends_with("no service"));
        assert!(table.read_after_now().unwrap_err().contains("empty"));
        assert!(table.read_after_now().unwrap_err().contains("panicked"));
        assert!(table.read_after_now().is_ok());
    }

    #[test]
    fn a_caller_that_panics_does_not_stop_the_table() {
        let (table, _queries) = counting(PATIENCE, |_| 0);
        table.after_now(|_| panic!("boom"));
        assert!(table.read_after_now().is_ok());
    }

    #[test]
    fn a_wmi_date_orders_across_offsets() {
        let micros = |text| cim_micros(text).unwrap();
        assert_eq!(micros("19700101000000.000001+000"), 1);
        assert_eq!(micros("19700101070000.500000+420"), 500_000);
        assert_eq!(micros("19691231210000.000000-180"), 0);
        assert_eq!(micros("20240301000000.000000+000"), 1_709_251_200_000_000);
        for bad in ["", "20240301000000", "2024030100000x.000000+000"] {
            assert_eq!(cim_micros(bad), None, "{bad}");
        }
    }

    #[cfg(windows)]
    #[test]
    fn the_system_table_describes_this_process() {
        let table = Table::system();
        let own = std::process::id();
        // Twice: the connection is kept between readings.
        for _ in 0..2 {
            let rows = table.read_after_now().unwrap();
            let row = rows.iter().find(|row| row.pid == own).unwrap();
            let name = std::env::current_exe().unwrap();
            let name = name.file_name().unwrap().to_string_lossy().into_owned();
            assert!(row.executable.ends_with(&name), "{}", row.executable);
            assert!(
                row.command_line.contains("deck_tauri"),
                "{}",
                row.command_line
            );
            let now = std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_micros() as u64;
            assert!(row.created <= now && now - row.created < 3_600_000_000);
            let parent = rows.iter().find(|parent| parent.pid == row.ppid).unwrap();
            assert!(parent.created <= row.created);
        }
    }
}
