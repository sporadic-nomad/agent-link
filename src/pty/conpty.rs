//! The PTY for direct spawns on Windows: a pseudoconsole, and the `CreateProcessW` call
//! that starts a program in it.
//!
//! **Why not portable-pty's.** When that call fails, portable-pty 0.9.0 logs the whole
//! command line as an error, and returns it too. Arguments can hold secrets, so they must
//! never be logged without opt-in. It logs before it returns, and keeps its pseudoconsole
//! private, so neither the log entry nor only that call can be replaced. **Errors here
//! never include arguments or environment values.** Shell spawns have no arguments on
//! Windows, so they still use portable-pty.
//!
//! The rest follows portable-pty 0.9.0: the pseudoconsole's flags, an app's own
//! `conpty.dll`, the environment, the program search and the quoting. The Windows checks
//! in `agent::DirectLaunchBuilder` depend on the last two. The differences are:
//!
//! - A NUL is refused, because Windows would ignore the text after it.
//! - A `PATHEXT` entry that is empty, isn't Unicode or has a path separator is skipped, and
//!   doesn't panic.
//! - `conpty.dll` is loaded only from the app's folder or System32. A normal search can
//!   include the working folder, which might not be trusted.
//! - The pipes close before the console (see `Master`).
//! - Exit code 259 counts as an exit, although Windows also uses it for "still running".
//!
//! The pure helpers compile everywhere for their tests; the rest is Windows-only.

use std::collections::BTreeMap;
use std::ffi::{OsStr, OsString};
use std::path::{PathBuf, is_separator};

use portable_pty::CommandBuilder;

#[cfg(windows)]
pub(super) use imp::open;

/// Adds `arg` to a command line, quoted if needed, so that the C runtime reads it as one
/// argument. `cmd.exe` has other rules, which this doesn't follow.
fn append_quoted(line: &mut Vec<u16>, arg: &[u16]) {
    const QUOTE: u16 = b'"' as u16;
    const BACKSLASH: u16 = b'\\' as u16;
    let needs_quotes = |unit: &u16| {
        [b' ', b'\t', b'\n', 0x0b, b'"']
            .map(u16::from)
            .contains(unit)
    };
    if !arg.is_empty() && !arg.iter().any(needs_quotes) {
        line.extend(arg);
        return;
    }
    line.push(QUOTE);
    let mut backslashes = 0;
    for &unit in arg {
        if unit == BACKSLASH {
            backslashes += 1;
        } else {
            if unit == QUOTE {
                // Doubles the backslashes before the quote, plus one for the quote.
                line.extend(std::iter::repeat_n(BACKSLASH, backslashes + 1));
            }
            backslashes = 0;
        }
        line.push(unit);
    }
    // Doubles the backslashes before the closing quote.
    line.extend(std::iter::repeat_n(BACKSLASH, backslashes));
    line.push(QUOTE);
}

/// `builder`'s environment, in the order that Windows expects. The builder lists only
/// variables that are Unicode, so this looks up `names` too. A variable that isn't Unicode
/// is left out only if it comes from the registry alone.
fn environment(
    builder: &CommandBuilder,
    names: impl IntoIterator<Item = OsString>,
) -> Vec<(OsString, OsString)> {
    let key = |name: &OsStr| match name.to_str() {
        Some(name) => OsString::from(name.to_lowercase()),
        None => name.to_owned(),
    };
    let mut variables: BTreeMap<OsString, (OsString, OsString)> = builder
        .iter_full_env_as_str()
        .map(|(name, value)| (key(name.as_ref()), (name.into(), value.into())))
        .collect();
    for name in names {
        if let Some(value) = builder.get_env(&name) {
            let value = value.to_owned();
            variables.entry(key(&name)).or_insert((name, value));
        }
    }
    variables.into_values().collect()
}

/// The file to start: in each `PATH` folder, `program` itself, then `program` with its
/// extension **replaced** by each one in `PATHEXT`. If none exists, or there is no `PATH`,
/// it's `program` unchanged.
fn find_program(builder: &CommandBuilder, program: &OsStr) -> PathBuf {
    // Splitting an empty `PATH` gives one empty folder, which means the host's own.
    let Some(path) = builder.get_env("PATH") else {
        return program.into();
    };
    let extensions = builder.get_env("PATHEXT").unwrap_or(OsStr::new(".EXE"));
    let extensions: Vec<PathBuf> = std::env::split_paths(extensions).collect();
    let extensions = || {
        let without_dot = |extension: &PathBuf| {
            // `with_extension` panics if there's a separator.
            let extension = extension.to_str().filter(|e| !e.contains(is_separator))?;
            Some(extension.get(1..)?.to_owned())
        };
        extensions.iter().filter_map(without_dot)
    };
    std::env::split_paths(path)
        .flat_map(|dir| {
            let exact = dir.join(program);
            let others: Vec<PathBuf> = extensions().map(|e| exact.with_extension(e)).collect();
            std::iter::once(exact).chain(others)
        })
        .find(|candidate| candidate.exists())
        .unwrap_or_else(|| program.into())
}

#[cfg(windows)]
mod imp {
    use std::ffi::{CStr, OsStr, OsString};
    use std::fs::File;
    use std::io::{self, Read, Write};
    use std::os::windows::ffi::OsStrExt;
    use std::os::windows::io::{AsRawHandle, FromRawHandle, OwnedHandle, RawHandle};
    use std::path::Path;
    use std::ptr::{null, null_mut};
    use std::sync::{Arc, Mutex, OnceLock, PoisonError};

    use portable_pty::{
        Child, ChildKiller, CommandBuilder, ExitStatus, MasterPty, PtyPair, PtySize, SlavePty,
    };
    use windows_sys::Win32::Foundation::{
        HANDLE, INVALID_HANDLE_VALUE, S_OK, WAIT_OBJECT_0, WAIT_TIMEOUT,
    };
    use windows_sys::Win32::System::Console::{COORD, HPCON};
    use windows_sys::Win32::System::LibraryLoader::{
        GetProcAddress, LOAD_LIBRARY_SEARCH_APPLICATION_DIR, LOAD_LIBRARY_SEARCH_SYSTEM32,
        LoadLibraryExW,
    };
    use windows_sys::Win32::System::Pipes::CreatePipe;
    use windows_sys::Win32::System::Threading::{
        CREATE_UNICODE_ENVIRONMENT, CreateProcessW, DeleteProcThreadAttributeList,
        EXTENDED_STARTUPINFO_PRESENT, GetExitCodeProcess, INFINITE,
        InitializeProcThreadAttributeList, PROC_THREAD_ATTRIBUTE_PSEUDOCONSOLE,
        PROCESS_INFORMATION, STARTF_USESTDHANDLES, STARTUPINFOEXW, TerminateProcess,
        UpdateProcThreadAttribute, WaitForSingleObject,
    };
    use windows_sys::core::HRESULT;

    use super::{append_quoted, environment, find_program};

    /// `PSEUDOCONSOLE_INHERIT_CURSOR`, `PSEUDOCONSOLE_RESIZE_QUIRK` and
    /// `PSEUDOCONSOLE_WIN32_INPUT_MODE`.
    const CONSOLE_FLAGS: u32 = 0x1 | 0x2 | 0x4;

    type Create = unsafe extern "system" fn(COORD, HANDLE, HANDLE, u32, *mut HPCON) -> HRESULT;
    type Resize = unsafe extern "system" fn(HPCON, COORD) -> HRESULT;
    type Close = unsafe extern "system" fn(HPCON);

    /// The pseudoconsole functions. They're looked up at run time, so that an app still
    /// starts on a Windows version that doesn't have them.
    struct Api {
        create: Create,
        resize: Resize,
        close: Close,
    }

    impl Api {
        /// From the app's own `conpty.dll` if it has one, else from Windows.
        fn get() -> io::Result<&'static Self> {
            static API: OnceLock<Option<Api>> = OnceLock::new();
            API.get_or_init(|| {
                let system = Self::load("kernel32.dll")?;
                Some(Self::load("conpty.dll").unwrap_or(system))
            })
            .as_ref()
            .ok_or_else(|| {
                let message = "this version of Windows has no pseudoconsole";
                io::Error::new(io::ErrorKind::Unsupported, message)
            })
        }

        fn load(dll: &str) -> Option<Self> {
            let dll: Vec<u16> = dll.encode_utf16().chain([0]).collect();
            let folders = LOAD_LIBRARY_SEARCH_APPLICATION_DIR | LOAD_LIBRARY_SEARCH_SYSTEM32;
            // SAFETY: `dll` ends with a NUL, and the file handle must be null. The library
            // is never unloaded, so its functions can be used until the process ends.
            let library = unsafe { LoadLibraryExW(dll.as_ptr(), null_mut(), folders) };
            if library.is_null() {
                return None;
            }
            let find = |name: &CStr| {
                // SAFETY: `library` is loaded, and `name` ends with a NUL.
                unsafe { GetProcAddress(library, name.as_ptr().cast()) }
            };
            type Found = unsafe extern "system" fn() -> isize;
            // SAFETY: these are the documented types of the functions with these names.
            unsafe {
                Some(Self {
                    create: std::mem::transmute::<Found, Create>(find(c"CreatePseudoConsole")?),
                    resize: std::mem::transmute::<Found, Resize>(find(c"ResizePseudoConsole")?),
                    close: std::mem::transmute::<Found, Close>(find(c"ClosePseudoConsole")?),
                })
            }
        }
    }

    fn check(step: &str, result: HRESULT) -> io::Result<()> {
        if result == S_OK {
            return Ok(());
        }
        Err(io::Error::other(format!("{step}: HRESULT {result:#010x}")))
    }

    fn coord(size: PtySize) -> COORD {
        let cells = |count: u16| i16::try_from(count).unwrap_or(i16::MAX);
        COORD {
            X: cells(size.cols),
            Y: cells(size.rows),
        }
    }

    struct Console {
        api: &'static Api,
        handle: HPCON,
    }

    impl Drop for Console {
        fn drop(&mut self) {
            // SAFETY: `handle` is open, and only this closes it.
            unsafe { (self.api.close)(self.handle) };
        }
    }

    /// Both ends of a new pipe, read end first. Child processes don't inherit them.
    fn pipe() -> io::Result<(OwnedHandle, OwnedHandle)> {
        let (mut read, mut write) = (null_mut(), null_mut());
        // SAFETY: both pointers are valid for the call. Null attributes and a size of 0
        // mean the defaults.
        if unsafe { CreatePipe(&mut read, &mut write, null(), 0) } == 0 {
            return Err(io::Error::last_os_error());
        }
        // SAFETY: both are new handles that nothing else owns.
        Ok(unsafe {
            (
                OwnedHandle::from_raw_handle(read),
                OwnedHandle::from_raw_handle(write),
            )
        })
    }

    /// A new pseudoconsole. `names` are variables that the program's environment can have
    /// besides the inherited ones (see [`environment`]).
    pub(in crate::pty) fn open(size: PtySize, names: Vec<OsString>) -> io::Result<PtyPair> {
        let api = Api::get()?;
        let (console_input, input) = pipe()?;
        let (output, console_output) = pipe()?;
        let mut handle: HPCON = 0;
        // SAFETY: both pipe handles are open, and `handle` is valid for the call. The
        // console makes its own copies of the pipe handles, so these can close afterwards.
        let result = unsafe {
            (api.create)(
                coord(size),
                console_input.as_raw_handle(),
                console_output.as_raw_handle(),
                CONSOLE_FLAGS,
                &mut handle,
            )
        };
        check("create the pseudoconsole", result)?;
        let console = Arc::new(Console { api, handle });
        Ok(PtyPair {
            slave: Box::new(Slave {
                console: Arc::clone(&console),
                names,
            }),
            master: Box::new(Master {
                output: output.into(),
                input: Mutex::new(Some(input.into())),
                size: Mutex::new(size),
                console,
            }),
        })
    }

    /// **The console must stay the last field, so that it closes after the pipes.**
    /// Closing it can wait until its output is read or can't be. The session's reader
    /// thread reads from its own copy of the pipe. If a spawn fails before that thread
    /// starts, nothing would read the output, so this must already be closed.
    struct Master {
        output: File,
        input: Mutex<Option<File>>,
        size: Mutex<PtySize>,
        console: Arc<Console>,
    }

    impl MasterPty for Master {
        fn resize(&self, size: PtySize) -> anyhow::Result<()> {
            let mut current = self.size.lock().unwrap_or_else(PoisonError::into_inner);
            // SAFETY: `console` keeps the handle open for the call.
            let result = unsafe { (self.console.api.resize)(self.console.handle, coord(size)) };
            check("resize the pseudoconsole", result)?;
            *current = size;
            Ok(())
        }

        fn get_size(&self) -> anyhow::Result<PtySize> {
            Ok(*self.size.lock().unwrap_or_else(PoisonError::into_inner))
        }

        fn try_clone_reader(&self) -> anyhow::Result<Box<dyn Read + Send>> {
            Ok(Box::new(self.output.try_clone()?))
        }

        fn take_writer(&self) -> anyhow::Result<Box<dyn Write + Send>> {
            let mut input = self.input.lock().unwrap_or_else(PoisonError::into_inner);
            let input = input.take();
            Ok(Box::new(input.ok_or_else(|| {
                io::Error::other("the writer was already taken")
            })?))
        }
    }

    struct Slave {
        console: Arc<Console>,
        names: Vec<OsString>,
    }

    impl SlavePty for Slave {
        fn spawn_command(
            &self,
            command: CommandBuilder,
        ) -> anyhow::Result<Box<dyn Child + Send + Sync>> {
            Ok(Box::new(self.spawn(&command)?))
        }
    }

    impl Slave {
        fn spawn(&self, command: &CommandBuilder) -> io::Result<Process> {
            let ([program, args @ ..], Some(cwd)) =
                (command.get_argv().as_slice(), command.get_cwd())
            else {
                let message = "a direct spawn needs a program and a working folder";
                return Err(io::Error::new(io::ErrorKind::InvalidInput, message));
            };
            let program = wide(find_program(command, program).as_os_str())?;
            let mut line = Vec::new();
            append_quoted(&mut line, &program);
            for arg in args {
                line.push(u16::from(b' '));
                append_quoted(&mut line, &wide(arg)?);
            }
            let program = with_nul(program);
            let mut line = with_nul(line);
            // `CreateProcessW` needs a full path.
            let cwd = with_nul(wide(std::path::absolute(Path::new(cwd))?.as_os_str())?);
            let environment = self.environment_block(command)?;

            let mut attributes = Attributes::new(&self.console)?;
            // SAFETY: plain data; all zeroes means "not set".
            let mut startup: STARTUPINFOEXW = unsafe { std::mem::zeroed() };
            startup.StartupInfo.cb = size_of::<STARTUPINFOEXW>() as u32;
            // Without these, the program could get this process's redirected handles
            // instead of the console's.
            startup.StartupInfo.dwFlags = STARTF_USESTDHANDLES;
            startup.StartupInfo.hStdInput = INVALID_HANDLE_VALUE;
            startup.StartupInfo.hStdOutput = INVALID_HANDLE_VALUE;
            startup.StartupInfo.hStdError = INVALID_HANDLE_VALUE;
            startup.lpAttributeList = attributes.as_mut_ptr();
            // SAFETY: plain data, which the call fills in.
            let mut info: PROCESS_INFORMATION = unsafe { std::mem::zeroed() };
            // SAFETY: every pointer is valid for the call. The text ends with a NUL, and
            // the environment with two. `line` can be changed, as the call requires. `cb`
            // and the flags say that `startup` is the extended type, and `attributes` and
            // the console in it outlive the call. No handles are inherited.
            let started = unsafe {
                CreateProcessW(
                    program.as_ptr(),
                    line.as_mut_ptr(),
                    null(),
                    null(),
                    0,
                    EXTENDED_STARTUPINFO_PRESENT | CREATE_UNICODE_ENVIRONMENT,
                    environment.as_ptr().cast(),
                    cwd.as_ptr(),
                    std::ptr::from_ref(&startup).cast(),
                    &mut info,
                )
            };
            if started == 0 {
                // Only Windows' own message: never add the command line to it.
                return Err(io::Error::last_os_error());
            }
            // SAFETY: both are new handles that nothing else owns. The thread's isn't needed.
            let (handle, _thread) = unsafe {
                (
                    OwnedHandle::from_raw_handle(info.hProcess),
                    OwnedHandle::from_raw_handle(info.hThread),
                )
            };
            Ok(Process {
                handle: Arc::new(handle),
                pid: info.dwProcessId,
            })
        }

        /// `NAME=value` for each variable, each ending with a NUL, then one more NUL.
        fn environment_block(&self, command: &CommandBuilder) -> io::Result<Vec<u16>> {
            let names = std::env::vars_os().map(|(name, _)| name);
            let names = names.chain(self.names.iter().cloned());
            let mut block = Vec::new();
            for (name, value) in environment(command, names) {
                block.extend(wide(&name)?);
                block.push(u16::from(b'='));
                block.extend(with_nul(wide(&value)?));
            }
            if block.is_empty() {
                block.push(0);
            }
            Ok(with_nul(block))
        }
    }

    /// Refuses a NUL, because Windows would ignore the text after it.
    fn wide(text: &OsStr) -> io::Result<Vec<u16>> {
        let text: Vec<u16> = text.encode_wide().collect();
        if text.contains(&0) {
            let message = "the command, working folder or environment contains a NUL character";
            return Err(io::Error::new(io::ErrorKind::InvalidInput, message));
        }
        Ok(text)
    }

    fn with_nul(mut text: Vec<u16>) -> Vec<u16> {
        text.push(0);
        text
    }

    /// The startup attributes that put a new process in a pseudoconsole. `usize` keeps the
    /// memory aligned for Windows.
    struct Attributes(Vec<usize>);

    impl Attributes {
        fn new(console: &Console) -> io::Result<Self> {
            let mut size = 0;
            // SAFETY: with a null list, the call only sets `size`. It always reports an
            // error, so the next call checks for one.
            unsafe { InitializeProcThreadAttributeList(null_mut(), 1, 0, &mut size) };
            let mut list = vec![0_usize; size.div_ceil(size_of::<usize>())];
            let pointer = list.as_mut_ptr().cast();
            // SAFETY: `list` has at least `size` bytes.
            if unsafe { InitializeProcThreadAttributeList(pointer, 1, 0, &mut size) } == 0 {
                return Err(io::Error::last_os_error());
            }
            // From here, dropping this also deletes the list.
            let mut attributes = Self(list);
            // SAFETY: the list has room for one attribute. This attribute's value is the
            // console handle itself, not a pointer to it.
            let updated = unsafe {
                UpdateProcThreadAttribute(
                    attributes.as_mut_ptr(),
                    0,
                    PROC_THREAD_ATTRIBUTE_PSEUDOCONSOLE as usize,
                    console.handle as *const _,
                    size_of::<HPCON>(),
                    null_mut(),
                    null(),
                )
            };
            if updated == 0 {
                return Err(io::Error::last_os_error());
            }
            Ok(attributes)
        }

        fn as_mut_ptr(&mut self) -> *mut std::ffi::c_void {
            self.0.as_mut_ptr().cast()
        }
    }

    impl Drop for Attributes {
        fn drop(&mut self) {
            // SAFETY: `new` only creates this once the list is initialised.
            unsafe { DeleteProcThreadAttributeList(self.as_mut_ptr()) };
        }
    }

    /// The open handle also keeps the process ID from being reused.
    #[derive(Clone, Debug)]
    struct Process {
        handle: Arc<OwnedHandle>,
        pid: u32,
    }

    impl Process {
        /// The exit status, or `None` if it's still running after `milliseconds`.
        fn wait_for(&self, milliseconds: u32) -> io::Result<Option<ExitStatus>> {
            let handle = self.handle.as_raw_handle();
            // SAFETY: `self` keeps the handle open for the call.
            match unsafe { WaitForSingleObject(handle, milliseconds) } {
                WAIT_OBJECT_0 => {}
                WAIT_TIMEOUT => return Ok(None),
                _ => return Err(io::Error::last_os_error()),
            }
            let mut code = 0;
            // SAFETY: as above, and `code` is valid for the call.
            if unsafe { GetExitCodeProcess(handle, &mut code) } == 0 {
                return Err(io::Error::last_os_error());
            }
            Ok(Some(ExitStatus::with_exit_code(code)))
        }
    }

    impl ChildKiller for Process {
        fn kill(&mut self) -> io::Result<()> {
            // SAFETY: `self` keeps the handle open for the call.
            if unsafe { TerminateProcess(self.handle.as_raw_handle(), 1) } == 0 {
                return Err(io::Error::last_os_error());
            }
            Ok(())
        }

        fn clone_killer(&self) -> Box<dyn ChildKiller + Send + Sync> {
            Box::new(self.clone())
        }
    }

    impl Child for Process {
        fn try_wait(&mut self) -> io::Result<Option<ExitStatus>> {
            self.wait_for(0)
        }

        fn wait(&mut self) -> io::Result<ExitStatus> {
            self.wait_for(INFINITE)?
                .ok_or_else(|| io::ErrorKind::TimedOut.into())
        }

        fn process_id(&self) -> Option<u32> {
            Some(self.pid)
        }

        fn as_raw_handle(&self) -> Option<RawHandle> {
            Some(self.handle.as_raw_handle())
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The expected text follows the C runtime's documented rules.
    #[test]
    fn arguments_are_quoted_for_the_c_runtime() {
        for (arg, expected) in [
            ("plain", "plain"),
            ("", r#""""#),
            ("two words", r#""two words""#),
            ("tab\there", "\"tab\there\""),
            (r"C:\dir\", r"C:\dir\"),
            (r"C:\a dir\", r#""C:\a dir\\""#),
            (r"C:\a dir\\", r#""C:\a dir\\\\""#),
            (r"C:\a dir\file", r#""C:\a dir\file""#),
            (r#"say "hi""#, r#""say \"hi\"""#),
            (r#"a\"b"#, r#""a\\\"b""#),
            (r#"a\\"b"#, r#""a\\\\\"b""#),
            ("naïve 🦀", "\"naïve 🦀\""),
        ] {
            let mut line = Vec::new();
            append_quoted(&mut line, &arg.encode_utf16().collect::<Vec<_>>());
            assert_eq!(String::from_utf16(&line).unwrap(), expected, "{arg:?}");
        }
    }

    fn not_unicode() -> OsString {
        #[cfg(windows)]
        return std::os::windows::ffi::OsStringExt::from_wide(&[u16::from(b'x'), 0xd800]);
        #[cfg(not(windows))]
        return std::os::unix::ffi::OsStringExt::from_vec(vec![b'x', 0xff]);
    }

    #[test]
    fn the_environment_is_sorted_and_keeps_values_that_are_not_unicode() {
        let mut builder = CommandBuilder::new("agent");
        builder.env_clear();
        builder.env("b_text", "1");
        builder.env("C_OTHER", not_unicode());
        builder.env("A_TEXT", "2");
        builder.env("REMOVED", "3");
        builder.env_remove("REMOVED");
        let names = ["REMOVED", "C_OTHER", "A_TEXT", "NEVER_SET"].map(OsString::from);
        let expected = [
            ("A_TEXT".into(), "2".into()),
            ("b_text".into(), "1".into()),
            ("C_OTHER".into(), not_unicode()),
        ];
        assert_eq!(environment(&builder, names), expected);

        builder.env_clear();
        assert!(environment(&builder, ["A_TEXT".into()]).is_empty());
    }

    /// The checks in `agent::DirectLaunchBuilder` depend on this order, and on extensions
    /// being replaced.
    #[test]
    fn the_program_search_tries_the_exact_name_then_replaces_the_extension() {
        let root = tempfile::tempdir().unwrap();
        let [first, second] = ["first", "second"].map(|name| root.path().join(name));
        for (dir, name) in [
            (&first, "agent.cmd"),
            (&first, "both"),
            (&first, "both.exe"),
            (&second, "agent.exe"),
            (&second, "exact.txt"),
        ] {
            std::fs::create_dir_all(dir).unwrap();
            std::fs::write(dir.join(name), "").unwrap();
        }
        let mut builder = CommandBuilder::new("agent");
        builder.env("PATH", std::env::join_paths([&first, &second]).unwrap());
        // Empty entries, a lone dot and separators must not cause a panic.
        let separator = format!(".a{}b", std::path::MAIN_SEPARATOR);
        let extensions = ["", ".exe", ".", "/", "./", ".a/b", &separator, ".cmd", ""];
        builder.env("PATHEXT", std::env::join_paths(extensions).unwrap());
        let missing = root.path().join("missing.exe");
        for (program, expected) in [
            ("agent".as_ref(), first.join("agent.cmd")),
            ("agent.exe".as_ref(), first.join("agent.cmd")),
            ("both".as_ref(), first.join("both")),
            ("exact.txt".as_ref(), second.join("exact.txt")),
            ("unknown".as_ref(), PathBuf::from("unknown")),
            (missing.as_os_str(), missing.clone()),
        ] {
            assert_eq!(find_program(&builder, program), expected, "{program:?}");
        }

        builder.env_remove("PATHEXT");
        builder.env_remove("PATH");
        // Without a `PATH`, nothing is replaced, even if `agent.cmd` exists.
        let exact = first.join("agent.exe");
        assert_eq!(find_program(&builder, exact.as_os_str()), exact);
        assert_eq!(
            find_program(&builder, "agent".as_ref()),
            PathBuf::from("agent")
        );
    }
}
