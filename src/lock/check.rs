//! Asks the system whether a password is right. It runs in a process of its own: the modules
//! that answer are somebody else's code, and may crash or never come back.
use super::{Secret, Verdict, myself};
use std::{
    ffi::{CStr, CString, c_char, c_int, c_void},
    io::{Read, Write},
    path::Path,
    process::Stdio,
    ptr,
    time::Duration,
};
use tokio::io::{AsyncReadExt, AsyncWriteExt};

/// The rules for lock screens that come with swaylock, then those every system has.
const SERVICES: [&str; 3] = ["swaylock", "login", "system-auth"];
const WRONG: u8 = 1;
const BROKEN: u8 = 2;
/// A wrong password takes some seconds on purpose.
const LIMIT: Duration = Duration::from_secs(40);

/// Runs beside the lock screen and answers it.
pub async fn ask(words: Secret) -> (Verdict, String) {
    tokio::time::timeout(LIMIT, talk(words))
        .await
        .ok()
        .and_then(Result::ok)
        .unwrap_or((Verdict::Unknown, String::new()))
}
async fn talk(words: Secret) -> std::io::Result<(Verdict, String)> {
    let mut command = myself();
    command
        .arg("--check")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped());
    let mut child = tokio::process::Command::from(command)
        .kill_on_drop(true)
        .spawn()?;
    let missing = std::io::ErrorKind::BrokenPipe;
    let mut input = child.stdin.take().ok_or(missing)?;
    input.write_all(words.0.as_bytes()).await?;
    drop((input, words));
    let mut said = String::new();
    let mut output = child.stdout.take().ok_or(missing)?;
    output.read_to_string(&mut said).await?;
    let verdict = match child.wait().await?.code() {
        Some(0) => Verdict::Right,
        Some(code) if code == i32::from(WRONG) => Verdict::Wrong,
        _ => Verdict::Unknown,
    };
    Ok((verdict, said.trim().to_owned()))
}
/// The account opens without a password. Asked once: a wrong guess may be counted.
pub fn open() -> bool {
    let status = crate::ipc::run("passwd", &["-S"]);
    status.split_whitespace().nth(1) == Some("NP")
}

// ---- Linux-PAM ---------------------------------------------------------------------
#[repr(C)]
struct Question {
    style: c_int,
    words: *const c_char,
}
#[repr(C)]
struct Reply {
    words: *mut c_char,
    code: c_int,
}
type Talk = extern "C" fn(c_int, *mut *const Question, *mut *mut Reply, *mut c_void) -> c_int;
#[repr(C)]
struct Conversation {
    talk: Talk,
    data: *mut c_void,
}
#[repr(C)]
struct Account {
    name: *const c_char,
}
// By its full name, so that building needs no development package.
#[link(name = "libpam.so.0", kind = "dylib", modifiers = "+verbatim")]
unsafe extern "C" {
    fn pam_start(
        service: *const c_char,
        user: *const c_char,
        talk: *const Conversation,
        handle: *mut *mut c_void,
    ) -> c_int;
    fn pam_authenticate(handle: *mut c_void, flags: c_int) -> c_int;
    fn pam_setcred(handle: *mut c_void, flags: c_int) -> c_int;
    fn pam_end(handle: *mut c_void, status: c_int) -> c_int;
}
unsafe extern "C" {
    fn getuid() -> u32;
    fn getpwuid(id: u32) -> *const Account;
    fn calloc(count: usize, size: usize) -> *mut c_void;
    fn strdup(words: *const c_char) -> *mut c_char;
}
const SUCCESS: c_int = 0;
const NO_MEMORY: c_int = 5;
const WRONG_PASSWORD: c_int = 7;
const NO_CONVERSATION: c_int = 19;
/// An unknown name is not our user's fault, but looks the same to them.
const ANSWERS: [c_int; 4] = [WRONG_PASSWORD, 10, 11, 6];
const REFRESH: c_int = 0x10;
const ASK_HIDDEN: c_int = 1;
const ASK_SHOWN: c_int = 2;

/// Answers every question with the password and passes remarks on, for example that an
/// account is closed for some minutes.
extern "C" fn converse(
    count: c_int,
    questions: *mut *const Question,
    replies: *mut *mut Reply,
    data: *mut c_void,
) -> c_int {
    let Ok(count @ 1..=32) = usize::try_from(count) else {
        return NO_CONVERSATION;
    };
    // SAFETY: PAM hands over `count` questions and frees the replies, which have to come from
    // the C allocator. `data` is the password given to `pam_start`, which outlives this call.
    unsafe {
        let all = calloc(count, size_of::<Reply>()).cast::<Reply>();
        if all.is_null() {
            return NO_MEMORY;
        }
        for i in 0..count {
            let question = &**questions.add(i);
            match question.style {
                ASK_HIDDEN | ASK_SHOWN => {
                    (*all.add(i)).words = strdup(data.cast::<c_char>().cast_const());
                }
                _ if !question.words.is_null() => {
                    let words = CStr::from_ptr(question.words).to_string_lossy();
                    let _ = writeln!(std::io::stdout(), "{}", words.trim());
                }
                _ => {}
            }
        }
        *replies = all;
    }
    SUCCESS
}
/// The name of the user this program belongs to, whatever the environment says.
fn user() -> Option<CString> {
    // SAFETY: the record stays valid until the next such call, and its name is copied.
    unsafe {
        let account = getpwuid(getuid());
        (!account.is_null() && !(*account).name.is_null())
            .then(|| CStr::from_ptr((*account).name).to_owned())
    }
}
/// `lock --check`: the password comes on standard input.
pub fn run() -> u8 {
    let mut words = Secret::default();
    words.0.reserve_exact(Secret::MOST + 1);
    let read = std::io::stdin()
        .take(Secret::MOST as u64)
        .read_to_string(&mut words.0);
    if read.is_err() || words.0.contains('\0') {
        return WRONG;
    }
    words.0.push('\0');
    let service = SERVICES.iter().find(|name| {
        ["/etc/pam.d", "/usr/lib/pam.d"]
            .iter()
            .any(|folder| Path::new(folder).join(name).is_file())
    });
    let (Some(user), Some(service)) = (user(), service.and_then(|s| CString::new(*s).ok())) else {
        return BROKEN;
    };
    let talk = Conversation {
        talk: converse,
        data: words.0.as_mut_ptr().cast(),
    };
    let mut handle = ptr::null_mut();
    // SAFETY: every pointer is valid until `pam_end`, and the handle is used only if it was made.
    let status = unsafe {
        if pam_start(service.as_ptr(), user.as_ptr(), &talk, &mut handle) != SUCCESS {
            return BROKEN;
        }
        let status = pam_authenticate(handle, 0);
        if status == SUCCESS {
            pam_setcred(handle, REFRESH);
        }
        pam_end(handle, status);
        status
    };
    match status {
        SUCCESS => 0,
        status if ANSWERS.contains(&status) => WRONG,
        status => {
            eprintln!("The password could not be checked (PAM error {status})");
            BROKEN
        }
    }
}
