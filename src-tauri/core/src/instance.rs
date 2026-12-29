//! **1台で1つだけ**動かす錠(窓もブラウザ版も同じ1つ)。
//!
//! `runtime\desktop.lock` を OS の錠で握る。名前は窓だけだったころのまま ── 4.9.10 以前の
//! 窓(PackagingTool.exe)とも止め合うため。4.9.10 以前のブラウザ版(`launch_guard` の field.lock・material.lock)は
//! 別の錠なので、Python が起動の前に確かめる(`existing` の知らせ)。
//! 錠はプロセスが終われば OS が外すので、落ちても残らない。

use std::fs::File;
use std::path::Path;

pub fn acquire(runtime: &Path) -> Option<File> {
    let _ = std::fs::create_dir_all(runtime);
    let file = std::fs::OpenOptions::new()
        .create(true)
        .truncate(false)
        .read(true)
        .write(true)
        .open(runtime.join("desktop.lock"))
        .ok()?;
    file.try_lock().ok().map(|_| file)
}

/// だれかが動いているか(握らずに見る)
pub fn held(runtime: &Path) -> bool {
    runtime.join("desktop.lock").exists() && acquire(runtime).is_none()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn 二つ目は取れず_終われば取れる() {
        let dir = std::env::temp_dir().join(format!("pt_lock_{}", std::process::id()));
        assert!(!held(&dir), "一度も起動していない");
        let first = acquire(&dir);
        assert!(first.is_some());
        assert!(acquire(&dir).is_none());
        assert!(held(&dir));
        drop(first);
        assert!(!held(&dir));
        let _ = std::fs::remove_dir_all(dir);
    }
}
