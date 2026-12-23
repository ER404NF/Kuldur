//! A shell command together with everything it started, so all of it can be
//! killed at once: on a timeout, on stop, and when Kuldur itself ends.
//!
//! Windows uses a job object that the system kills when Kuldur's handle closes,
//! even after a crash. Unix uses a process group; for background processes a
//! small watchdog shell kills the group once its pipe to Kuldur closes.

use std::sync::atomic::{AtomicBool, Ordering};

use tokio::process::Child;

pub struct Tree {
    #[cfg(windows)]
    job: std::os::windows::io::OwnedHandle,
    #[cfg(unix)]
    group: i32,
    #[cfg(unix)]
    watchdog: std::sync::Mutex<Option<std::process::Child>>,
    released: AtomicBool,
}

#[cfg(windows)]
impl Tree {
    /// `_outlive_crash` matters only on Unix; the job object always covers it.
    pub fn attach(child: &Child, _outlive_crash: bool) -> std::io::Result<Self> {
        use std::os::windows::io::{AsRawHandle, FromRawHandle, OwnedHandle};
        use windows_sys::Win32::System::JobObjects::{
            AssignProcessToJobObject, CreateJobObjectW, JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE,
        };
        let process = child
            .raw_handle()
            .ok_or_else(|| std::io::Error::other("the process already ended"))?;
        // SAFETY: null arguments ask for an unnamed job with default security; the
        // returned handle is checked, then owned (and closed) by OwnedHandle.
        let job = unsafe {
            let raw = CreateJobObjectW(std::ptr::null(), std::ptr::null());
            if raw.is_null() {
                return Err(std::io::Error::last_os_error());
            }
            OwnedHandle::from_raw_handle(raw)
        };
        let tree = Self {
            job,
            released: AtomicBool::new(false),
        };
        tree.set_limit(JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE)?;
        // SAFETY: both handles are open for the duration of the call.
        if unsafe { AssignProcessToJobObject(tree.job.as_raw_handle(), process) } == 0 {
            return Err(std::io::Error::last_os_error());
        }
        Ok(tree)
    }

    fn set_limit(&self, flags: u32) -> std::io::Result<()> {
        use std::os::windows::io::AsRawHandle;
        use windows_sys::Win32::System::JobObjects::{
            JOBOBJECT_EXTENDED_LIMIT_INFORMATION, JobObjectExtendedLimitInformation,
            SetInformationJobObject,
        };
        let mut info = JOBOBJECT_EXTENDED_LIMIT_INFORMATION::default();
        info.BasicLimitInformation.LimitFlags = flags;
        // SAFETY: the pointer and size describe `info`, which outlives the call.
        let ok = unsafe {
            SetInformationJobObject(
                self.job.as_raw_handle(),
                JobObjectExtendedLimitInformation,
                (&raw const info).cast(),
                size_of_val(&info) as u32,
            )
        };
        if ok == 0 {
            return Err(std::io::Error::last_os_error());
        }
        Ok(())
    }

    pub fn kill(&self) {
        use std::os::windows::io::AsRawHandle;
        // SAFETY: the job handle is open for as long as `self` lives.
        unsafe {
            windows_sys::Win32::System::JobObjects::TerminateJobObject(self.job.as_raw_handle(), 1);
        }
    }

    /// The command finished normally: leave whatever it launched running.
    pub fn release(&self) {
        self.released.store(true, Ordering::Relaxed);
        let _ = self.set_limit(0);
    }
}

#[cfg(unix)]
impl Tree {
    pub fn attach(child: &Child, outlive_crash: bool) -> std::io::Result<Self> {
        use std::{
            os::unix::process::CommandExt,
            process::{Command, Stdio},
        };
        let group = child
            .id()
            .ok_or_else(|| std::io::Error::other("the process already ended"))?
            as i32;
        let watchdog = if outlive_crash {
            Some(
                Command::new("/bin/sh")
                    .args(["-c", "cat >/dev/null; kill -9 \"-$1\"", "kuldur-watchdog"])
                    .arg(group.to_string())
                    .stdin(Stdio::piped())
                    .stdout(Stdio::null())
                    .stderr(Stdio::null())
                    .process_group(0)
                    .spawn()?,
            )
        } else {
            None
        };
        Ok(Self {
            group,
            watchdog: std::sync::Mutex::new(watchdog),
            released: AtomicBool::new(false),
        })
    }

    fn dismiss_watchdog(&self) {
        if let Ok(mut slot) = self.watchdog.lock()
            && let Some(mut watchdog) = slot.take()
        {
            let _ = watchdog.kill();
            let _ = watchdog.wait();
        }
    }

    pub fn kill(&self) {
        self.dismiss_watchdog();
        // SAFETY: a negative pid addresses the group this command was started in.
        unsafe {
            libc::kill(-self.group, libc::SIGKILL);
        }
    }

    /// The command finished normally: leave whatever it launched running.
    pub fn release(&self) {
        self.released.store(true, Ordering::Relaxed);
        self.dismiss_watchdog();
    }
}

impl Drop for Tree {
    fn drop(&mut self) {
        if !self.released.load(Ordering::Relaxed) {
            self.kill();
        }
    }
}
