use std::{
    io,
    process::{Child, ChildStderr, ChildStdout, Command, ExitStatus},
};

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
    use windows_sys::Win32::System::JobObjects::{
        AssignProcessToJobObject, CreateJobObjectW, JobObjectExtendedLimitInformation,
        SetInformationJobObject, JOBOBJECT_EXTENDED_LIMIT_INFORMATION, JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE,
    };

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
}
