//! Optional one-shot presentation notification for the authenticated
//! session supervisor. This is a visual lifecycle hint, never authorization.
use std::{fs::File, io::{self,Write}, sync::Mutex};
static NOTICE: Mutex<Option<File>> = Mutex::new(None);
static WALLPAPER_NOTICE: Mutex<Option<File>> = Mutex::new(None);

/// Independent non-privileged observer notification; never shares the
/// authentication readiness pipe or determines authorization.
pub fn install_wallpaper_notice(file: File) -> io::Result<()> {
    let mut notice = WALLPAPER_NOTICE.lock().map_err(|_| io::Error::other("wallpaper notice lock"))?;
    if notice.is_some() { return Err(io::Error::other("wallpaper notice already installed")); }
    *notice = Some(file);
    Ok(())
}
pub fn install_presentation_notice(file: File) -> io::Result<()> {
    let mut notice = NOTICE.lock().map_err(|_| io::Error::other("presentation notice lock"))?;
    if notice.is_some() { return Err(io::Error::other("presentation notice already installed")); }
    *notice = Some(file);
    Ok(())
}
fn deliver_once(notice: &Mutex<Option<File>>) {
    if let Ok(mut notice) = notice.lock() {
        if let Some(mut file) = notice.take() {
            let _ = file.write_all(b"P");
        }
    }
}
pub(super) fn presented() { deliver_once(&NOTICE); deliver_once(&WALLPAPER_NOTICE); }

#[cfg(test)]
mod tests {
    use super::*;
    use std::{io::Read, os::fd::FromRawFd};
    #[test]
    fn presentation_notice_is_one_shot_and_closes_pipe() {
        let mut fds = [0; 2];
        assert_eq!(unsafe { libc::pipe2(fds.as_mut_ptr(), libc::O_CLOEXEC | libc::O_NONBLOCK) }, 0);
        let mut read = unsafe { File::from_raw_fd(fds[0]) };
        let notice = Mutex::new(Some(unsafe { File::from_raw_fd(fds[1]) }));
        deliver_once(&notice);
        deliver_once(&notice);
        let mut bytes = Vec::new();
        read.read_to_end(&mut bytes).unwrap();
        assert_eq!(bytes, b"P");
        assert!(notice.lock().unwrap().is_none());
    }
}
