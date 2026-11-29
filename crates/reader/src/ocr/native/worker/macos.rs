use super::*;
use std::{
    ffi::{CString, c_int},
    io::{Read, Write},
    mem::size_of_val,
    os::{
        fd::{AsRawFd, FromRawFd, RawFd},
        unix::{ffi::OsStrExt, net::UnixStream},
    },
    ptr,
    sync::atomic::{AtomicBool, Ordering},
    thread,
};

const WORKER_FD: RawFd = 3;
const SOCKET_ARG: &str = "socket";

fn configure(socket: &UnixStream) -> io::Result<()> {
    let yes: c_int = 1;
    if unsafe {
        libc::setsockopt(
            socket.as_raw_fd(),
            libc::SOL_SOCKET,
            libc::SO_NOSIGPIPE,
            ptr::from_ref(&yes).cast(),
            size_of_val(&yes) as libc::socklen_t,
        )
    } != 0
    {
        return Err(io::Error::last_os_error());
    }
    socket.set_nonblocking(true)
}

fn inherited_socket() -> io::Result<UnixStream> {
    let mut kind: c_int = 0;
    let mut size = size_of_val(&kind) as libc::socklen_t;
    if unsafe {
        libc::getsockopt(
            WORKER_FD,
            libc::SOL_SOCKET,
            libc::SO_TYPE,
            ptr::from_mut(&mut kind).cast(),
            &mut size,
        )
    } != 0
    {
        return Err(io::Error::last_os_error());
    }
    if kind != libc::SOCK_STREAM {
        return Err(io::Error::from(io::ErrorKind::InvalidInput));
    }
    // The worker entry point owns the descriptor passed in by posix_spawn.
    let socket = unsafe { UnixStream::from_raw_fd(WORKER_FD) };
    if !socket.local_addr()?.is_unnamed() || !socket.peer_addr()?.is_unnamed() {
        return Err(io::Error::from(io::ErrorKind::InvalidInput));
    }
    configure(&socket)?;
    Ok(socket)
}

fn poll(fd: RawFd, events: libc::c_short, duration: Duration) -> io::Result<bool> {
    let mut ready = libc::pollfd {
        fd,
        events,
        revents: 0,
    };
    let count = unsafe { libc::poll(&mut ready, 1, duration.as_millis().max(1) as c_int) };
    if count < 0 {
        let err = io::Error::last_os_error();
        if err.kind() != io::ErrorKind::Interrupted {
            return Err(err);
        }
    }
    Ok(count > 0)
}

struct Channel<'a, F> {
    socket: &'a UnixStream,
    cancelled: F,
    deadline: Instant,
}

impl<F: Fn() -> bool> Channel<'_, F> {
    fn transfer(
        &self,
        size: usize,
        events: libc::c_short,
        mut operation: impl FnMut(usize) -> io::Result<usize>,
    ) -> Result<(), OcrError> {
        let mut offset = 0;
        while offset < size {
            let interval = wait_interval(self.deadline, &self.cancelled)?;
            match operation(offset) {
                Ok(0) => return Err(error(FAILED)),
                Ok(count) => offset += count,
                Err(err) if err.kind() == io::ErrorKind::Interrupted => (),
                Err(err) if err.kind() == io::ErrorKind::WouldBlock => {
                    poll(self.socket.as_raw_fd(), events, interval)
                        .map_err(|err| os_error("Wait for OCR data", err))?;
                }
                Err(err) => return Err(os_error("Transfer OCR data", err)),
            }
        }
        Ok(())
    }

    fn read(&self, bytes: &mut [u8]) -> Result<(), OcrError> {
        self.transfer(bytes.len(), libc::POLLIN, |offset| {
            (&*self.socket).read(&mut bytes[offset..])
        })
    }

    fn write(&self, bytes: &[u8]) -> Result<(), OcrError> {
        self.transfer(bytes.len(), libc::POLLOUT, |offset| {
            (&*self.socket).write(&bytes[offset..])
        })
    }

    fn read_words<const N: usize>(&self) -> Result<[i32; N], OcrError> {
        let mut words = [[0; 4]; N];
        self.read(words.as_flattened_mut())?;
        Ok(words.map(i32::from_le_bytes))
    }

    fn write_words<const N: usize>(&self, words: [i32; N]) -> Result<(), OcrError> {
        self.write(words.map(i32::to_le_bytes).as_flattened())
    }
}

fn spawn_status(status: c_int, operation: &str) -> Result<(), OcrError> {
    if status == 0 {
        Ok(())
    } else {
        Err(os_error(operation, io::Error::from_raw_os_error(status)))
    }
}

struct SpawnActions(libc::posix_spawn_file_actions_t);

impl Drop for SpawnActions {
    fn drop(&mut self) {
        unsafe { libc::posix_spawn_file_actions_destroy(&mut self.0) };
    }
}

struct SpawnAttributes(libc::posix_spawnattr_t);

impl Drop for SpawnAttributes {
    fn drop(&mut self) {
        unsafe { libc::posix_spawnattr_destroy(&mut self.0) };
    }
}

struct Worker(Option<libc::pid_t>);

impl Worker {
    fn launch(socket: &UnixStream) -> Result<Self, OcrError> {
        // A different source descriptor ensures the spawn action also clears close-on-exec.
        let duplicate = if socket.as_raw_fd() == WORKER_FD {
            let fd =
                unsafe { libc::fcntl(socket.as_raw_fd(), libc::F_DUPFD_CLOEXEC, WORKER_FD + 1) };
            if fd < 0 {
                return Err(os_error("Duplicate OCR socket", io::Error::last_os_error()));
            }
            Some(unsafe { UnixStream::from_raw_fd(fd) })
        } else {
            None
        };
        let fd = duplicate.as_ref().unwrap_or(socket).as_raw_fd();
        let mut actions = ptr::null_mut();
        spawn_status(
            unsafe { libc::posix_spawn_file_actions_init(&mut actions) },
            "Initialize OCR process actions",
        )?;
        let mut actions = SpawnActions(actions);
        spawn_status(
            unsafe { libc::posix_spawn_file_actions_adddup2(&mut actions.0, fd, WORKER_FD) },
            "Inherit OCR socket",
        )?;
        let mut attrs = ptr::null_mut();
        spawn_status(
            unsafe { libc::posix_spawnattr_init(&mut attrs) },
            "Initialize OCR process attributes",
        )?;
        let mut attrs = SpawnAttributes(attrs);
        spawn_status(
            unsafe {
                libc::posix_spawnattr_setflags(
                    &mut attrs.0,
                    libc::POSIX_SPAWN_CLOEXEC_DEFAULT as libc::c_short,
                )
            },
            "Limit inherited OCR descriptors",
        )?;
        let exe = std::env::current_exe().map_err(|err| os_error("Locate OCR executable", err))?;
        let exe = CString::new(exe.as_os_str().as_bytes()).map_err(|_| error(FAILED))?;
        let switch = CString::new(SWITCH).unwrap();
        let argument = CString::new(SOCKET_ARG).unwrap();
        let args = [
            exe.as_ptr().cast_mut(),
            switch.as_ptr().cast_mut(),
            argument.as_ptr().cast_mut(),
            ptr::null_mut(),
        ];
        let mut pid = 0;
        spawn_status(
            unsafe {
                libc::posix_spawn(
                    &mut pid,
                    exe.as_ptr(),
                    &actions.0,
                    &attrs.0,
                    args.as_ptr(),
                    *libc::_NSGetEnviron(),
                )
            },
            "Start OCR worker",
        )?;
        Ok(Self(Some(pid)))
    }

    fn try_wait(&mut self) -> io::Result<Option<c_int>> {
        let pid = self.0.expect("unreaped OCR worker");
        loop {
            let mut status = 0;
            match unsafe { libc::waitpid(pid, &mut status, libc::WNOHANG) } {
                0 => return Ok(None),
                -1 => {
                    let err = io::Error::last_os_error();
                    if err.kind() == io::ErrorKind::Interrupted {
                        continue;
                    }
                    if err.raw_os_error() == Some(libc::ECHILD) {
                        self.0 = None;
                    }
                    return Err(err);
                }
                _ => {
                    self.0 = None;
                    return Ok(Some(status));
                }
            }
        }
    }

    fn wait(&mut self, deadline: Instant, cancelled: &impl Fn() -> bool) -> Result<(), OcrError> {
        loop {
            let interval = wait_interval(deadline, cancelled)?;
            if let Some(status) = self
                .try_wait()
                .map_err(|err| os_error("Wait for OCR worker", err))?
            {
                if libc::WIFEXITED(status) && libc::WEXITSTATUS(status) == 0 {
                    return Ok(());
                }
                return Err(error(FAILED));
            }
            thread::sleep(interval);
        }
    }
}

impl Drop for Worker {
    fn drop(&mut self) {
        if self.0.is_none() || !matches!(self.try_wait(), Ok(None)) {
            return;
        }
        let pid = self.0.expect("unreaped OCR worker");
        unsafe {
            libc::kill(pid, libc::SIGKILL);
            while libc::waitpid(pid, ptr::null_mut(), 0) == -1
                && io::Error::last_os_error().kind() == io::ErrorKind::Interrupted
            {}
        }
    }
}

pub(in crate::ocr::native) fn read(
    page: &GrayPage<'_>,
    language: Option<usize>,
    cancelled: &impl Fn() -> bool,
) -> Result<Reading, OcrError> {
    let deadline = Instant::now() + TIMEOUT;
    check_active(deadline, cancelled)?;
    let (parent, child) = UnixStream::pair().map_err(|err| os_error("Create OCR socket", err))?;
    configure(&parent).map_err(|err| os_error("Configure OCR socket", err))?;
    let mut worker = Worker::launch(&child)?;
    drop(child);
    let channel = Channel {
        socket: &parent,
        cancelled,
        deadline,
    };
    let WorkerRequest {
        width,
        height,
        dpi,
        language,
    } = WorkerRequest::new(page, language);
    channel.write_words([width, height, dpi, language])?;
    channel.write(page.pixels)?;
    let [language, a, b, c, d, size] = channel.read_words()?;
    let reply = WorkerReply {
        language,
        alternatives: [a, b, c, d],
        text_size: size as u32,
    };
    let mut text = vec![0; reply.text_len()?];
    channel.read(&mut text)?;
    worker.wait(deadline, cancelled)?;
    Ok(reading_from_worker(reply, text))
}

fn watch_parent(socket: &UnixStream, deadline: Instant, done: &AtomicBool) {
    while !done.load(Ordering::Acquire) {
        let Some(left) = deadline.checked_duration_since(Instant::now()) else {
            break;
        };
        if !matches!(
            poll(
                socket.as_raw_fd(),
                libc::POLLIN,
                left.min(Duration::from_millis(50))
            ),
            Ok(false)
        ) {
            break;
        }
    }
    if !done.load(Ordering::Acquire) {
        // Exit this worker even if the native recognizer has stopped reporting progress.
        unsafe { libc::_exit(1) };
    }
}

pub(in crate::ocr::native) fn run(argument: &str) -> Result<(), OcrError> {
    if argument != SOCKET_ARG {
        return Err(error(FAILED));
    }
    let socket = inherited_socket().map_err(|err| os_error("Open OCR socket", err))?;
    let deadline = Instant::now() + TIMEOUT;
    let channel = Channel {
        socket: &socket,
        cancelled: || false,
        deadline,
    };
    let [width, height, dpi, language] = channel.read_words()?;
    let request = WorkerRequest {
        width,
        height,
        dpi,
        language,
    };
    let mut pixels = vec![0; request.pixel_count()?];
    channel.read(&mut pixels)?;
    let done = AtomicBool::new(false);
    let reading = thread::scope(|scope| {
        scope.spawn(|| watch_parent(&socket, deadline, &done));
        let result = request.recognize(&pixels, deadline);
        done.store(true, Ordering::Release);
        result
    })?;
    let WorkerReply {
        language,
        alternatives: [a, b, c, d],
        text_size,
    } = reading.reply;
    channel.write_words([language, a, b, c, d, text_size as i32])?;
    channel.write(reading.text.as_bytes())
}
