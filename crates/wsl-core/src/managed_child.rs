use std::{
    io,
    process::{Child, ChildStderr, ChildStdout, Command, ExitStatus},
    sync::atomic::{AtomicBool, Ordering},
    time::{Duration, Instant},
};

/// Cancellation signal backed by an atomic flag and, on Windows, a manual-reset
/// kernel event so waiting threads wake immediately without polling.
pub struct CancelToken {
    flag: AtomicBool,
    #[cfg(windows)]
    event: Option<std::os::windows::io::OwnedHandle>,
}

impl Default for CancelToken {
    fn default() -> Self {
        Self::new()
    }
}

impl CancelToken {
    pub fn new() -> Self {
        Self {
            flag: AtomicBool::new(false),
            #[cfg(windows)]
            event: windows::create_event(true).ok(),
        }
    }

    pub fn cancel(&self) {
        self.flag.store(true, Ordering::Release);
        #[cfg(windows)]
        if let Some(event) = &self.event {
            windows::set_event(event);
        }
    }

    pub fn reset(&self) {
        self.flag.store(false, Ordering::Release);
        #[cfg(windows)]
        if let Some(event) = &self.event {
            windows::reset_event(event);
        }
    }

    pub fn is_cancelled(&self) -> bool {
        self.flag.load(Ordering::Acquire)
    }

    #[cfg(windows)]
    fn raw_event(&self) -> Option<windows_sys::Win32::Foundation::HANDLE> {
        use std::os::windows::io::AsRawHandle;
        self.event.as_ref().map(AsRawHandle::as_raw_handle)
    }
}

/// Auto-reset event used to wake a streaming waiter when new output arrives.
#[cfg(windows)]
pub(crate) struct AutoResetEvent(std::os::windows::io::OwnedHandle);

#[cfg(windows)]
impl AutoResetEvent {
    pub fn new() -> Option<Self> {
        windows::create_event(false).ok().map(Self)
    }

    pub fn signal(&self) {
        windows::set_event(&self.0);
    }

    fn raw(&self) -> windows_sys::Win32::Foundation::HANDLE {
        use std::os::windows::io::AsRawHandle;
        self.0.as_raw_handle()
    }
}

#[cfg(not(windows))]
pub(crate) struct AutoResetEvent;

#[cfg(not(windows))]
impl AutoResetEvent {
    pub fn new() -> Option<Self> { Some(Self) }
    pub fn signal(&self) {}
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum WaitOutcome {
    Exited(ExitStatus),
    Cancelled,
    TimedOut,
}

pub(crate) enum StreamWait {
    Exited(ExitStatus),
    Signaled,
    Cancelled,
    TimedOut,
}

/// Owns the client process and, when supported by the host, its Windows job.
pub struct ManagedChild {
    child: Child,
    #[cfg(windows)]
    job: Option<std::os::windows::io::OwnedHandle>,
}

impl ManagedChild {
    pub fn spawn(command: &mut Command) -> io::Result<Self> {
        #[cfg(windows)]
        let job = windows::create_job().ok();
        let child = command.spawn()?;
        #[cfg(windows)]
        let job = job.filter(|job| windows::assign(job, &child));
        Ok(Self {
            child,
            #[cfg(windows)]
            job,
        })
    }

    pub fn take_stdout(&mut self) -> Option<ChildStdout> { self.child.stdout.take() }
    pub fn take_stderr(&mut self) -> Option<ChildStderr> { self.child.stderr.take() }
    pub fn take_stdin(&mut self) -> Option<std::process::ChildStdin> { self.child.stdin.take() }

    pub fn try_wait(&mut self) -> io::Result<Option<ExitStatus>> {
        let status = self.child.try_wait()?;
        // Descendants can still hold redirected pipes after the client exits.
        if status.is_some() {
            #[cfg(windows)]
            drop(self.job.take());
        }
        Ok(status)
    }

    pub fn wait_exit(&mut self, timeout: Duration, cancel: Option<&CancelToken>) -> io::Result<WaitOutcome> {
        let cancels: [&CancelToken; 1] = match cancel {
            Some(token) => [token],
            None => return self.wait_exit_any(timeout, &[]),
        };
        self.wait_exit_any(timeout, &cancels)
    }

    pub fn wait_exit_any(&mut self, timeout: Duration, cancels: &[&CancelToken]) -> io::Result<WaitOutcome> {
        match self.wait_inner(timeout, cancels, None)? {
            StreamWait::Exited(status) => Ok(WaitOutcome::Exited(status)),
            StreamWait::Cancelled => Ok(WaitOutcome::Cancelled),
            StreamWait::TimedOut | StreamWait::Signaled => Ok(WaitOutcome::TimedOut),
        }
    }

    pub(crate) fn wait_stream(
        &mut self,
        timeout: Duration,
        cancel: Option<&CancelToken>,
        wakeup: Option<&AutoResetEvent>,
    ) -> io::Result<StreamWait> {
        match cancel {
            Some(token) => self.wait_inner(timeout, &[token], wakeup),
            None => self.wait_inner(timeout, &[], wakeup),
        }
    }

    fn wait_inner(
        &mut self,
        timeout: Duration,
        cancels: &[&CancelToken],
        wakeup: Option<&AutoResetEvent>,
    ) -> io::Result<StreamWait> {
        if cancels.iter().any(|token| token.is_cancelled()) {
            return Ok(StreamWait::Cancelled);
        }
        if let Some(status) = self.try_wait()? {
            return Ok(StreamWait::Exited(status));
        }
        #[cfg(windows)]
        {
            use std::os::windows::io::AsRawHandle;
            let started = Instant::now();
            loop {
                if cancels.iter().any(|token| token.is_cancelled()) {
                    return Ok(StreamWait::Cancelled);
                }
                let remaining = timeout.saturating_sub(started.elapsed());
                if remaining.is_zero() {
                    if let Some(status) = self.try_wait()? {
                        return Ok(StreamWait::Exited(status));
                    }
                    return Ok(StreamWait::TimedOut);
                }
                let mut handles = Vec::with_capacity(2 + cancels.len());
                handles.push(self.child.as_raw_handle());
                let wakeup_slot = wakeup.map(|ev| {
                    let idx = handles.len();
                    handles.push(ev.raw());
                    idx
                });
                let cancel_start = handles.len();
                for token in cancels {
                    if let Some(ev) = token.raw_event() {
                        handles.push(ev);
                    }
                }
                let slice_ms = if handles.len() == 1 + usize::from(wakeup.is_some()) && cancels.iter().any(|c| c.raw_event().is_none()) {
                    remaining.as_millis().min(40) as u32
                } else {
                    remaining.as_millis().min(u128::from(u32::MAX - 1)) as u32
                };
                match windows::wait_multiple(&handles, slice_ms)? {
                    Some(0) => {
                        if let Some(status) = self.try_wait()? {
                            return Ok(StreamWait::Exited(status));
                        }
                    }
                    Some(idx) if wakeup_slot == Some(idx) => return Ok(StreamWait::Signaled),
                    Some(idx) if idx >= cancel_start => return Ok(StreamWait::Cancelled),
                    Some(_) | None => {
                        if started.elapsed() >= timeout {
                            if let Some(status) = self.try_wait()? {
                                return Ok(StreamWait::Exited(status));
                            }
                            return Ok(StreamWait::TimedOut);
                        }
                    }
                }
            }
        }
        #[cfg(not(windows))]
        {
            let _ = wakeup;
            let started = Instant::now();
            loop {
                if cancels.iter().any(|token| token.is_cancelled()) {
                    return Ok(StreamWait::Cancelled);
                }
                if let Some(status) = self.try_wait()? {
                    return Ok(StreamWait::Exited(status));
                }
                if started.elapsed() >= timeout {
                    return Ok(StreamWait::TimedOut);
                }
                std::thread::sleep(Duration::from_millis(20));
            }
        }
    }

    pub fn stop(&mut self) {
        #[cfg(windows)]
        drop(self.job.take());
        if !matches!(self.child.try_wait(), Ok(Some(_))) {
            let _ = self.child.kill();
            let _ = self.child.wait();
        }
    }
}

impl Drop for ManagedChild {
    fn drop(&mut self) { self.stop(); }
}

#[cfg(windows)]
mod windows {
    use std::{io, mem, os::windows::io::{AsRawHandle, FromRawHandle, OwnedHandle}, process::Child, ptr};
    use windows_sys::Win32::{
        Foundation::{HANDLE, WAIT_FAILED, WAIT_OBJECT_0, WAIT_TIMEOUT},
        System::{
            JobObjects::{
                AssignProcessToJobObject, CreateJobObjectW, JobObjectExtendedLimitInformation,
                SetInformationJobObject, JOBOBJECT_EXTENDED_LIMIT_INFORMATION, JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE,
            },
            Threading::{CreateEventW, ResetEvent, SetEvent, WaitForMultipleObjects},
        },
    };

    pub(super) fn create_event(manual_reset: bool) -> io::Result<OwnedHandle> {
        let raw = unsafe { CreateEventW(ptr::null(), i32::from(manual_reset), 0, ptr::null()) };
        if raw.is_null() {
            return Err(io::Error::last_os_error());
        }
        Ok(unsafe { OwnedHandle::from_raw_handle(raw) })
    }

    pub(super) fn set_event(event: &OwnedHandle) {
        unsafe { SetEvent(event.as_raw_handle()); }
    }

    pub(super) fn reset_event(event: &OwnedHandle) {
        unsafe { ResetEvent(event.as_raw_handle()); }
    }

    pub(super) fn wait_multiple(handles: &[HANDLE], timeout_ms: u32) -> io::Result<Option<usize>> {
        let result = unsafe { WaitForMultipleObjects(handles.len() as u32, handles.as_ptr(), 0, timeout_ms) };
        if result == WAIT_TIMEOUT {
            return Ok(None);
        }
        if result == WAIT_FAILED {
            return Err(io::Error::last_os_error());
        }
        let idx = (result - WAIT_OBJECT_0) as usize;
        Ok((idx < handles.len()).then_some(idx))
    }

    pub(super) fn create_job() -> io::Result<OwnedHandle> {
        let raw = unsafe { CreateJobObjectW(ptr::null(), ptr::null()) };
        if raw.is_null() { return Err(io::Error::last_os_error()); }
        // The returned handle is non-inheritable and owned by this process.
        let job = unsafe { OwnedHandle::from_raw_handle(raw) };
        let mut limits = JOBOBJECT_EXTENDED_LIMIT_INFORMATION::default();
        limits.BasicLimitInformation.LimitFlags = JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE;
        let result = unsafe {
            SetInformationJobObject(
                job.as_raw_handle(), JobObjectExtendedLimitInformation,
                ptr::from_ref(&limits).cast(), mem::size_of_val(&limits) as u32,
            )
        };
        if result == 0 { return Err(io::Error::last_os_error()); }
        Ok(job)
    }

    pub(super) fn assign(job: &OwnedHandle, child: &Child) -> bool {
        // Some launchers already constrain the process in a non-nestable job.
        // In that case the caller still owns, stops, and waits for the client.
        unsafe { AssignProcessToJobObject(job.as_raw_handle(), child.as_raw_handle()) != 0 }
    }
}

#[cfg(all(test, windows))]
mod tests {
    use super::*;
    use std::{os::windows::process::CommandExt, process::Stdio, thread, time::Duration};

    #[test]
    fn closing_job_reaps_the_started_client() {
        let mut command = Command::new(crate::system_program("cmd.exe"));
        command.args(["/d", "/c", "set /p value="])
            .creation_flags(0x0800_0000)
            .stdin(Stdio::piped()).stdout(Stdio::null()).stderr(Stdio::null());
        let mut process = ManagedChild::spawn(&mut command).unwrap();
        assert!(process.try_wait().unwrap().is_none());
        let job = process.job.take().expect("test process should be assigned to a job");
        drop(job);
        for _ in 0..50 {
            if process.try_wait().unwrap().is_some() { return; }
            thread::sleep(Duration::from_millis(20));
        }
        panic!("job close did not terminate the client");
    }

    #[test]
    fn cancel_token_wakes_wait_exit_without_polling_delay() {
        let mut command = Command::new(crate::system_program("cmd.exe"));
        command.args(["/d", "/c", "set /p value="])
            .creation_flags(0x0800_0000)
            .stdin(Stdio::piped()).stdout(Stdio::null()).stderr(Stdio::null());
        let mut process = ManagedChild::spawn(&mut command).unwrap();
        let token = std::sync::Arc::new(CancelToken::new());
        let signal = std::sync::Arc::clone(&token);
        let sleeper = thread::spawn(move || {
            thread::sleep(Duration::from_millis(30));
            signal.cancel();
        });
        let started = Instant::now();
        let outcome = process.wait_exit(Duration::from_secs(10), Some(&token)).unwrap();
        assert_eq!(outcome, WaitOutcome::Cancelled);
        assert!(started.elapsed() < Duration::from_secs(2), "cancel took {:?}", started.elapsed());
        process.stop();
        sleeper.join().unwrap();
    }
}
