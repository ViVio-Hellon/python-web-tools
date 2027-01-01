//! プロセスまわり(OS を直に呼ぶ所はここに集める)。

use std::process::Child;

/// 起動時刻(OS の値そのまま)。動いていなければ `None`。
/// 番号は使い回されるので、必ずこの値と組で本人かを確かめる
#[cfg(windows)]
pub fn started(pid: u32) -> Option<u64> {
    unsafe {
        let h = win::OpenProcess(0x1000, 0, pid); // PROCESS_QUERY_LIMITED_INFORMATION
        if h.is_null() {
            return None;
        }
        let (mut c, mut e, mut k, mut u, mut code) = (0u64, 0u64, 0u64, 0u64, 0u32);
        let ok = win::GetProcessTimes(h, &mut c, &mut e, &mut k, &mut u) != 0;
        let alive = win::GetExitCodeProcess(h, &mut code) != 0 && code == 259; // STILL_ACTIVE
        win::CloseHandle(h);
        (ok && alive).then_some(c)
    }
}

#[cfg(not(windows))]
pub fn started(pid: u32) -> Option<u64> {
    let stat = std::fs::read_to_string(format!("/proc/{pid}/stat")).ok()?;
    let fields: Vec<&str> = stat.rsplit_once(')')?.1.split_whitespace().collect();
    if fields.first() == Some(&"Z") {
        return None; // 終わったが親が片付けていない
    }
    fields.get(19)?.parse().ok()
}

/// 起動時刻(1970年からの秒)
pub fn started_epoch(pid: u32) -> Option<f64> {
    let raw = started(pid)? as f64;
    #[cfg(windows)]
    return Some(raw / 1e7 - 11_644_473_600.0); // 1601年からの 100ns
    #[cfg(not(windows))]
    {
        let stat = std::fs::read_to_string("/proc/stat").ok()?;
        let boot: f64 = stat.lines().find_map(|l| l.strip_prefix("btime "))?.trim().parse().ok()?;
        Some(boot + raw / 100.0)
    }
}

/// 起こしたときのコマンドライン(取れなければ空)
pub fn command_line(pid: u32) -> String {
    #[cfg(windows)]
    {
        let ask = format!("(Get-CimInstance Win32_Process -Filter 'ProcessId={pid}').CommandLine");
        let mut c = std::process::Command::new("powershell.exe");
        c.args(["-NoProfile", "-NonInteractive", "-Command", &format!("[Console]::OutputEncoding=[Text.Encoding]::UTF8;{ask}")]).stdin(std::process::Stdio::null());
        std::os::windows::process::CommandExt::creation_flags(&mut c, 0x0800_0000);
        c.output().map(|o| String::from_utf8_lossy(&o.stdout).trim().to_string()).unwrap_or_default()
    }
    #[cfg(not(windows))]
    std::fs::read(format!("/proc/{pid}/cmdline")).map(|b| String::from_utf8_lossy(&b).replace('\0', " ").trim().to_string()).unwrap_or_default()
}

/// 子(Access の変換)ごと落とす。本人かは呼ぶ側が確かめる
pub fn kill_tree(pid: u32) -> bool {
    #[cfg(windows)]
    {
        let mut c = std::process::Command::new("taskkill");
        c.args(["/PID", &pid.to_string(), "/T", "/F"]).stdin(std::process::Stdio::null()).stdout(std::process::Stdio::null()).stderr(std::process::Stdio::null());
        std::os::windows::process::CommandExt::creation_flags(&mut c, 0x0800_0000);
        if c.status().is_ok_and(|s| s.success()) {
            return true;
        }
    }
    kill(pid)
}

/// 落とす(--stop --force で答えなかったときだけ。本人かは呼ぶ側が確かめる)
#[cfg(windows)]
pub fn kill(pid: u32) -> bool {
    unsafe {
        let h = win::OpenProcess(0x0001, 0, pid); // PROCESS_TERMINATE
        if h.is_null() {
            return false;
        }
        let ok = win::TerminateProcess(h, 1) != 0;
        win::CloseHandle(h);
        ok
    }
}

#[cfg(not(windows))]
pub fn kill(pid: u32) -> bool {
    extern "C" {
        fn kill(pid: i32, sig: i32) -> i32;
    }
    unsafe { kill(pid as i32, 9) == 0 }
}

/// 自分の標準入出力を、これから起こす子へ引き継がせない。
///
/// ランチャーは exe の標準出力をパイプで読む。Windows では引き継げる取っ手が子(Python)にも
/// 渡るので、そのままだと契約の標準出力を Python が握り続けてしまう
pub fn keep_std_handles_private() {
    #[cfg(windows)]
    unsafe {
        for n in [-10i32, -11, -12] {
            let h = win::GetStdHandle(n as u32);
            if !h.is_null() && h as isize != -1 {
                win::SetHandleInformation(h, 1, 0); // HANDLE_FLAG_INHERIT を外す
            }
        }
    }
}

/// 標準出力がどこにもつながっていないときだけ、呼び出し元のコンソールへ書けるようにする。
/// パイプ・ファイルにつながっているとき(ランチャー・bat)は、それをそのまま使う(契約 §10)
pub fn attach_console() {
    #[cfg(windows)]
    unsafe {
        let h = win::GetStdHandle(-11i32 as u32);
        if h.is_null() || h as isize == -1 {
            win::AttachConsole(u32::MAX); // 親のコンソール
        }
    }
}

/// 人がキーを押して答えられる窓から呼ばれたか(stop.bat の「強制終了しますか」を出してよいか)。
///
/// ランチャーなどが窓を出さずに呼んだとき、質問を出すと誰も答えられずに止まり続ける
#[cfg(windows)]
pub fn can_ask() -> bool {
    unsafe {
        win::AttachConsole(u32::MAX);
        let window = win::GetConsoleWindow();
        if window.is_null() {
            return false; // コンソールが無い・窓なしで起こされた
        }
        // ふつうのコンソールの窓が隠れている(ウィンドウ非表示で起こされた)。
        // Windows Terminal の下では別の種類の見えない窓になるので、種類も見る
        let mut name = [0u16; 64];
        let n = win::GetClassNameW(window, name.as_mut_ptr(), 64).max(0) as usize;
        if String::from_utf16_lossy(&name[..n]) == "ConsoleWindowClass" && win::IsWindowVisible(window) == 0 {
            return false;
        }
        // 標準入力が差し替えられていない(キーボードのまま)
        let input = win::GetStdHandle(-10i32 as u32);
        let mut mode = 0u32;
        input.is_null() || input as isize == -1 || win::GetConsoleMode(input, &mut mode) != 0
    }
}

#[cfg(not(windows))]
pub fn can_ask() -> bool {
    use std::io::IsTerminal;
    std::io::stdin().is_terminal()
}

/// 自分が起こした Python を、自分と一緒に終わらせる(自分が落ちても Python を残さない)。
/// 入れるのは自分が起こしたものだけ。ランチャー・自分自身は入れない
pub fn tie_to_me(child: &Child) {
    #[cfg(windows)]
    unsafe {
        use std::os::windows::io::AsRawHandle;
        use std::sync::OnceLock;
        static JOB: OnceLock<usize> = OnceLock::new();
        let job = *JOB.get_or_init(|| {
            let job = win::CreateJobObjectW(std::ptr::null_mut(), std::ptr::null());
            if !job.is_null() {
                let mut limits: win::ExtendedLimits = std::mem::zeroed();
                limits.basic.flags = 0x2000; // JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE
                win::SetInformationJobObject(
                    job,
                    9, // JobObjectExtendedLimitInformation
                    &limits as *const _ as *const _,
                    std::mem::size_of::<win::ExtendedLimits>() as u32,
                );
            }
            job as usize
        });
        if job != 0 && win::AssignProcessToJobObject(job as _, child.as_raw_handle() as _) == 0 {
            crate::logs::info("Python を外枠と一緒に終わる組に入れられませんでした(そのまま続けます)");
        }
    }
    #[cfg(not(windows))]
    let _ = child;
}

/// 窓がまだ無いときの知らせ。ランチャー管理下と、押す人のいない自動の確認では出さない
pub fn notice(text: &str) {
    crate::logs::info(&format!("知らせ: {text}"));
    if crate::control::launcher() || std::env::var_os("PACKAGING_TOOL_QUIET").is_some() {
        return;
    }
    #[cfg(windows)]
    unsafe {
        let wide = |s: &str| s.encode_utf16().chain(std::iter::once(0)).collect::<Vec<u16>>();
        let (t, c) = (wide(text), wide(&crate::config::display_name()));
        win::MessageBoxW(std::ptr::null_mut(), t.as_ptr(), c.as_ptr(), 0x40);
    }
    #[cfg(not(windows))]
    crate::control::out_line(text);
}

#[cfg(windows)]
mod win {
    use std::ffi::c_void;
    pub type Handle = *mut c_void;

    #[repr(C)]
    pub struct BasicLimits {
        pub process_time: i64,
        pub job_time: i64,
        pub flags: u32,
        pub min_set: usize,
        pub max_set: usize,
        pub active: u32,
        pub affinity: usize,
        pub priority: u32,
        pub scheduling: u32,
    }
    #[repr(C)]
    pub struct ExtendedLimits {
        pub basic: BasicLimits,
        pub io: [u64; 6],
        pub memory: [usize; 4],
    }

    #[link(name = "kernel32")]
    extern "system" {
        pub fn OpenProcess(access: u32, inherit: i32, pid: u32) -> Handle;
        pub fn GetProcessTimes(h: Handle, c: *mut u64, e: *mut u64, k: *mut u64, u: *mut u64) -> i32;
        pub fn GetExitCodeProcess(h: Handle, code: *mut u32) -> i32;
        pub fn TerminateProcess(h: Handle, code: u32) -> i32;
        pub fn CloseHandle(h: Handle) -> i32;
        pub fn GetStdHandle(n: u32) -> Handle;
        pub fn SetHandleInformation(h: Handle, mask: u32, flags: u32) -> i32;
        pub fn AttachConsole(pid: u32) -> i32;
        pub fn GetConsoleWindow() -> Handle;
        pub fn GetConsoleMode(h: Handle, mode: *mut u32) -> i32;
        pub fn CreateJobObjectW(attrs: *mut c_void, name: *const u16) -> Handle;
        pub fn SetInformationJobObject(job: Handle, class: i32, info: *const c_void, len: u32) -> i32;
        pub fn AssignProcessToJobObject(job: Handle, process: Handle) -> i32;
    }
    #[link(name = "user32")]
    extern "system" {
        pub fn IsWindowVisible(w: Handle) -> i32;
        pub fn GetClassNameW(w: Handle, name: *mut u16, max: i32) -> i32;
        pub fn MessageBoxW(w: Handle, text: *const u16, caption: *const u16, kind: u32) -> i32;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn 自分は動いていて_終わった子は居ない() {
        assert!(started(std::process::id()).is_some());
        let mut child = std::process::Command::new(if cfg!(windows) { "whoami" } else { "true" })
            .stdout(std::process::Stdio::null())
            .spawn()
            .unwrap();
        let pid = child.id();
        child.wait().unwrap();
        drop(child);
        assert!(started(pid).is_none());
    }
}
