//! Thin Win32 helpers: volume enumeration, cluster size, compressed sizes,
//! directory listing.

use std::path::Path;

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum DriveKind {
    Fixed,
    Removable,
    Remote,
    CdRom,
    RamDisk,
    Unknown,
}

#[derive(Clone, Debug)]
pub struct Drive {
    /// `C:\`
    pub root: String,
    pub label: String,
    /// File system name, e.g. `NTFS`, `FAT32`, `exFAT`.
    pub fs: String,
    pub kind: DriveKind,
    pub total: u64,
    pub free: u64,
}

impl Drive {
    pub fn display(&self) -> String {
        let letter = self.root.trim_end_matches('\\');
        let label = if self.label.is_empty() {
            // As Explorer names them.
            match self.kind {
                DriveKind::Removable => tr!("Removable Disk", "Съёмный диск"),
                DriveKind::Remote => tr!("Network Drive", "Сетевой диск"),
                DriveKind::CdRom => tr!("CD Drive", "Дисковод CD"),
                DriveKind::RamDisk => tr!("RAM Disk", "RAM-диск"),
                DriveKind::Fixed | DriveKind::Unknown => tr!("Local Disk", "Локальный диск"),
            }
        } else {
            self.label.as_str()
        };
        format!("{letter} ({label})")
    }
}

fn wide(s: &str) -> Vec<u16> {
    s.encode_utf16().chain(std::iter::once(0)).collect()
}

fn wide_path(p: &Path) -> Vec<u16> {
    use std::os::windows::ffi::OsStrExt;
    p.as_os_str().encode_wide().chain(std::iter::once(0)).collect()
}

/// Paths this long or longer need the `\\?\` prefix for most Win32 calls.
const MAX_PATH: usize = 260;

/// `p` as a NUL-terminated wide string that Win32 file functions accept
/// even past `MAX_PATH`: a long absolute path gets the `\\?\` prefix
/// (`\\?\UNC\` for a share), as `std::fs` does for its own calls. Such a
/// path is taken literally, so `/` becomes `\`; shorter paths stay as
/// they are.
fn wide_long_path(p: &Path) -> Vec<u16> {
    let s = p.to_string_lossy();
    let long = s.encode_utf16().count() >= MAX_PATH;
    let text = if !long || s.starts_with(r"\\?\") || s.starts_with(r"\\.\") {
        return wide_path(p);
    } else if let Some(share) = s.strip_prefix(r"\\") {
        format!(r"\\?\UNC\{}", share.replace('/', "\\"))
    } else if crate::scan::mft::drive_letter(p).is_some() {
        format!(r"\\?\{}", s.replace('/', "\\"))
    } else {
        return wide_path(p);
    };
    wide(&text)
}

/// Roots of the logical drives (`C:\`), from a bitmask: instant, no I/O.
pub fn drive_roots() -> Vec<String> {
    use windows_sys::Win32::Storage::FileSystem::GetLogicalDrives;
    let mask = unsafe { GetLogicalDrives() };
    (0..26u8)
        .filter(|i| mask & (1 << i) != 0)
        .map(|i| format!("{}:\\", (b'A' + i) as char))
        .collect()
}

/// Label, type, file system and capacity of the drive at `root`; `None` if
/// it is not ready (empty card reader, etc.). This touches the volume, so a
/// disconnected network drive can take seconds.
pub fn drive_info(root: &str) -> Option<Drive> {
    use windows_sys::Win32::Storage::FileSystem::GetVolumeInformationW;
    let wroot = wide(root);
    let kind = drive_kind(root);
    let mut label_buf = [0u16; 261];
    let mut fs_buf = [0u16; 261];
    let ok = unsafe {
        GetVolumeInformationW(
            wroot.as_ptr(),
            label_buf.as_mut_ptr(),
            label_buf.len() as u32,
            std::ptr::null_mut(),
            std::ptr::null_mut(),
            std::ptr::null_mut(),
            fs_buf.as_mut_ptr(),
            fs_buf.len() as u32,
        )
    };
    if ok == 0 {
        return None;
    }
    let from_buf = |b: &[u16]| {
        let len = b.iter().position(|&c| c == 0).unwrap_or(b.len());
        String::from_utf16_lossy(&b[..len])
    };
    let space = disk_space(Path::new(root)).unwrap_or_default();
    Some(Drive {
        root: root.to_string(),
        label: from_buf(&label_buf),
        fs: from_buf(&fs_buf),
        kind,
        total: space.total,
        free: space.free,
    })
}

/// Type of the drive at `root` (`C:\`). Unlike [`drive_info`] this does
/// not touch the volume, so it is quick even for a network drive whose
/// server is away.
pub fn drive_kind(root: &str) -> DriveKind {
    use windows_sys::Win32::Storage::FileSystem::GetDriveTypeW;
    // Values of DRIVE_* from winbase.h.
    const DRIVE_REMOVABLE: u32 = 2;
    const DRIVE_FIXED: u32 = 3;
    const DRIVE_REMOTE: u32 = 4;
    const DRIVE_CDROM: u32 = 5;
    const DRIVE_RAMDISK: u32 = 6;
    let wroot = wide(root);
    match unsafe { GetDriveTypeW(wroot.as_ptr()) } {
        DRIVE_FIXED => DriveKind::Fixed,
        DRIVE_REMOVABLE => DriveKind::Removable,
        DRIVE_REMOTE => DriveKind::Remote,
        DRIVE_CDROM => DriveKind::CdRom,
        DRIVE_RAMDISK => DriveKind::RamDisk,
        _ => DriveKind::Unknown,
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct DiskSpace {
    pub total: u64,
    pub free: u64,
}

/// Capacity and free bytes of the volume (or network share) holding `path`.
pub fn disk_space(path: &Path) -> Option<DiskSpace> {
    use windows_sys::Win32::Storage::FileSystem::GetDiskFreeSpaceExW;
    let wpath = wide_path(path);
    let (mut available, mut total, mut free) = (0u64, 0u64, 0u64);
    let ok = unsafe { GetDiskFreeSpaceExW(wpath.as_ptr(), &mut available, &mut total, &mut free) };
    (ok != 0).then_some(DiskSpace { total, free })
}

/// Root of the volume (or share) holding `path`, NUL-terminated.
fn volume_root(path: &Path) -> Option<[u16; 512]> {
    use windows_sys::Win32::Storage::FileSystem::GetVolumePathNameW;
    let wpath = wide_path(path);
    let mut vol = [0u16; 512];
    let ok = unsafe { GetVolumePathNameW(wpath.as_ptr(), vol.as_mut_ptr(), vol.len() as u32) };
    (ok != 0).then_some(vol)
}

/// Name of the file system of the volume holding `path` (`NTFS`, `exFAT`).
pub fn file_system(path: &Path) -> Option<String> {
    use windows_sys::Win32::Storage::FileSystem::GetVolumeInformationW;
    let vol = volume_root(path)?;
    let mut fs_buf = [0u16; 261];
    let ok = unsafe {
        GetVolumeInformationW(
            vol.as_ptr(),
            std::ptr::null_mut(),
            0,
            std::ptr::null_mut(),
            std::ptr::null_mut(),
            std::ptr::null_mut(),
            fs_buf.as_mut_ptr(),
            fs_buf.len() as u32,
        )
    };
    let len = fs_buf.iter().position(|&c| c == 0).unwrap_or(fs_buf.len());
    (ok != 0).then(|| String::from_utf16_lossy(&fs_buf[..len]))
}

/// Bytes per cluster for the volume containing `path` (4096 on failure).
pub fn cluster_size(path: &Path) -> u64 {
    use windows_sys::Win32::Storage::FileSystem::GetDiskFreeSpaceW;
    let Some(vol) = volume_root(path) else {
        return 4096;
    };
    let mut spc = 0u32;
    let mut bps = 0u32;
    let mut free = 0u32;
    let mut total = 0u32;
    let ok = unsafe { GetDiskFreeSpaceW(vol.as_ptr(), &mut spc, &mut bps, &mut free, &mut total) };
    if ok != 0 && spc > 0 && bps > 0 {
        spc as u64 * bps as u64
    } else {
        4096
    }
}

/// Actual on-disk size of a compressed or sparse file, if obtainable.
pub fn compressed_size(path: &Path) -> Option<u64> {
    use windows_sys::Win32::Foundation::{GetLastError, NO_ERROR};
    use windows_sys::Win32::Storage::FileSystem::{GetCompressedFileSizeW, INVALID_FILE_SIZE};
    let wpath = wide_long_path(path);
    let mut high = 0u32;
    let low = unsafe { GetCompressedFileSizeW(wpath.as_ptr(), &mut high) };
    if low == INVALID_FILE_SIZE && unsafe { GetLastError() } != NO_ERROR {
        return None;
    }
    Some(((high as u64) << 32) | low as u64)
}

/// Repaint the caption and frame of window `hwnd` after its dark-mode
/// attribute changed: Windows 10 keeps the old colours until the next
/// non-client repaint (a resize, a change of focus). Flipping the caption
/// to the other activation state and back forces one. The functions come
/// from user32 directly, to spare another `windows-sys` feature.
pub fn refresh_caption(hwnd: isize) {
    #[link(name = "user32")]
    unsafe extern "system" {
        fn SendMessageW(hwnd: isize, msg: u32, wparam: usize, lparam: isize) -> isize;
        fn GetActiveWindow() -> isize;
    }
    const WM_NCACTIVATE: u32 = 0x0086;
    unsafe {
        let active = GetActiveWindow() == hwnd;
        SendMessageW(hwnd, WM_NCACTIVATE, usize::from(!active), 0);
        SendMessageW(hwnd, WM_NCACTIVATE, usize::from(active), 0);
    }
}

/// Cloak window `hwnd` (`DWMWA_CLOAK`) or show it again: a cloaked window
/// is shown, sized and painted as usual, only DWM leaves it off the screen.
/// dwmapi is declared by hand, as user32 in `refresh_caption`.
pub fn cloak(hwnd: isize, on: bool) {
    #[link(name = "dwmapi")]
    unsafe extern "system" {
        fn DwmSetWindowAttribute(
            hwnd: isize,
            attribute: u32,
            value: *const core::ffi::c_void,
            size: u32,
        ) -> i32;
    }
    const DWMWA_CLOAK: u32 = 13;
    let value = i32::from(on);
    unsafe {
        DwmSetWindowAttribute(hwnd, DWMWA_CLOAK, (&raw const value).cast(), 4);
    }
}

/// The window procedure `quiet_moves` replaced, and whether the user is
/// moving or sizing the window (between `WM_ENTERSIZEMOVE` and
/// `WM_EXITSIZEMOVE`).
static PREV_WNDPROC: std::sync::atomic::AtomicIsize = std::sync::atomic::AtomicIsize::new(0);
static IN_SIZE_MOVE: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

#[link(name = "user32")]
unsafe extern "system" {
    fn SetWindowLongPtrW(hwnd: isize, index: i32, value: isize) -> isize;
    fn CallWindowProcW(prev: isize, hwnd: isize, msg: u32, wparam: usize, lparam: isize) -> isize;
}

/// Let window `hwnd` be dragged without repainting at every step. winit
/// turns each `WM_WINDOWPOSCHANGED` of a move into a `Moved` event, and
/// egui repaints on it: while the window is dragged, every step of the
/// move loop waits for a frame to be presented (two refreshes of the
/// screen while the window moves, whatever the MSAA), and the window skips
/// steps and lags behind the mouse in jerks (measured with a steady drag
/// at ~65 steps a second: a quarter of the steps lost, pauses of 32 ms at
/// the 90th percentile, against 17 ms without the repaints). A window
/// that only moves needs no new frame (DWM moves
/// its picture; eframe reads the position anew every frame), so during the
/// move loop such a notification reaches winit with `SWP_NOMOVE` set. A
/// resize, a snap or a change of monitor passes unchanged. user32 is
/// declared by hand, as in `refresh_caption`.
pub fn quiet_moves(hwnd: isize) {
    const GWLP_WNDPROC: i32 = -4;
    let ours: unsafe extern "system" fn(isize, u32, usize, isize) -> isize = quiet_moves_proc;
    if PREV_WNDPROC.load(std::sync::atomic::Ordering::Relaxed) != 0 {
        return;
    }
    let prev = unsafe { SetWindowLongPtrW(hwnd, GWLP_WNDPROC, ours as usize as isize) };
    PREV_WNDPROC.store(prev, std::sync::atomic::Ordering::Relaxed);
}

unsafe extern "system" fn quiet_moves_proc(hwnd: isize, msg: u32, wparam: usize, lparam: isize) -> isize {
    use std::sync::atomic::Ordering::Relaxed;
    const WM_WINDOWPOSCHANGED: u32 = 0x0047;
    const WM_ENTERSIZEMOVE: u32 = 0x0231;
    const WM_EXITSIZEMOVE: u32 = 0x0232;
    const SWP_NOSIZE: u32 = 0x0001;
    const SWP_NOMOVE: u32 = 0x0002;
    #[repr(C)]
    #[derive(Clone, Copy)]
    struct WindowPos {
        hwnd: isize,
        insert_after: isize,
        x: i32,
        y: i32,
        cx: i32,
        cy: i32,
        flags: u32,
    }
    let prev = PREV_WNDPROC.load(Relaxed);
    match msg {
        WM_ENTERSIZEMOVE => IN_SIZE_MOVE.store(true, Relaxed),
        WM_EXITSIZEMOVE => IN_SIZE_MOVE.store(false, Relaxed),
        WM_WINDOWPOSCHANGED if lparam != 0 && IN_SIZE_MOVE.load(Relaxed) => {
            // SAFETY: for this message `lparam` points to a WINDOWPOS.
            let mut pos = unsafe { *(lparam as *const WindowPos) };
            if pos.flags & SWP_NOSIZE != 0 && pos.flags & SWP_NOMOVE == 0 {
                pos.flags |= SWP_NOMOVE;
                return unsafe { CallWindowProcW(prev, hwnd, msg, wparam, (&raw mut pos) as isize) };
            }
        }
        _ => {}
    }
    unsafe { CallWindowProcW(prev, hwnd, msg, wparam, lparam) }
}

/// Show `text` in a system message box with an error icon, waiting until
/// it is closed. It needs no window of the app, so it also works when the
/// app is failing. user32 is declared by hand, as in `refresh_caption`.
pub fn error_box(title: &str, text: &str) {
    #[link(name = "user32")]
    unsafe extern "system" {
        fn MessageBoxW(hwnd: isize, text: *const u16, caption: *const u16, kind: u32) -> i32;
    }
    const MB_ICONERROR: u32 = 0x10;
    const MB_SETFOREGROUND: u32 = 0x1_0000;
    let (text, title) = (wide(text), wide(title));
    unsafe {
        MessageBoxW(0, text.as_ptr(), title.as_ptr(), MB_ICONERROR | MB_SETFOREGROUND);
    }
}

/// Windows' name for files with extension `ext` (without the dot), as the
/// Type column of Explorer shows it: `MP4 Video`, `Текстовый документ`, in
/// the language of Windows.
pub fn type_description(ext: &str) -> Option<String> {
    use windows_sys::Win32::UI::Shell::{ASSOCF_NOTRUNCATE, ASSOCSTR_FRIENDLYDOCNAME, AssocQueryStringW};
    let assoc: Vec<u16> = format!(".{ext}").encode_utf16().chain(Some(0)).collect();
    let mut buf = vec![0u16; 260];
    let mut len = buf.len() as u32;
    let hr = unsafe {
        AssocQueryStringW(
            ASSOCF_NOTRUNCATE,
            ASSOCSTR_FRIENDLYDOCNAME,
            assoc.as_ptr(),
            std::ptr::null(),
            buf.as_mut_ptr(),
            &mut len,
        )
    };
    if hr != 0 {
        return None;
    }
    // The length counts the terminating zero.
    let text = String::from_utf16_lossy(&buf[..(len as usize).saturating_sub(1).min(buf.len())]);
    (!text.trim().is_empty()).then_some(text)
}

/// Whether Windows shows its interface in Russian (primary language of
/// the user's UI language, `LANG_RUSSIAN`).
pub fn ui_language_is_russian() -> bool {
    const LANG_RUSSIAN: u16 = 0x19;
    let id = unsafe { windows_sys::Win32::Globalization::GetUserDefaultUILanguage() };
    id & 0x3FF == LANG_RUSSIAN
}

/// Offset of local time from UTC in seconds, as Windows applies it now
/// (daylight saving included), for showing dates the way Explorer does.
pub fn utc_offset() -> i64 {
    use windows_sys::Win32::Foundation::FILETIME;
    use windows_sys::Win32::Storage::FileSystem::FileTimeToLocalFileTime;
    let ticks = (crate::model::unix_now() as u64 + 11_644_473_600) * 10_000_000;
    let utc = FILETIME {
        dwLowDateTime: ticks as u32,
        dwHighDateTime: (ticks >> 32) as u32,
    };
    let mut local = FILETIME {
        dwLowDateTime: 0,
        dwHighDateTime: 0,
    };
    if unsafe { FileTimeToLocalFileTime(&utc, &mut local) } == 0 {
        return 0;
    }
    let local = ((local.dwHighDateTime as u64) << 32) | local.dwLowDateTime as u64;
    (local as i64 - ticks as i64) / 10_000_000
}

/// One entry of a directory listing.
#[derive(Debug)]
pub struct DirEntry {
    pub name: String,
    pub attrs: u32,
    /// Reparse tag when `attrs` has `FILE_ATTRIBUTE_REPARSE_POINT`.
    pub reparse_tag: u32,
    /// Logical size (end of file).
    pub size: u64,
    /// Allocated size as listed: whole clusters, except for data kept in
    /// the file's MFT record on NTFS, where it is the data's length rounded
    /// to 8 bytes. Stale for the second and later names of a hard link.
    pub alloc: u64,
    /// Last write time in Unix seconds, 0 if unknown.
    pub modified: u32,
}

impl DirEntry {
    /// Symbolic link, junction or another name-surrogate reparse point: the
    /// same rule as `std::fs::FileType::is_symlink`.
    pub fn is_link(&self) -> bool {
        const FILE_ATTRIBUTE_REPARSE_POINT: u32 = 0x400;
        const NAME_SURROGATE_BIT: u32 = 0x2000_0000;
        self.attrs & FILE_ATTRIBUTE_REPARSE_POINT != 0 && self.reparse_tag & NAME_SURROGATE_BIT != 0
    }

    pub fn is_dir(&self) -> bool {
        const FILE_ATTRIBUTE_DIRECTORY: u32 = 0x10;
        self.attrs & FILE_ATTRIBUTE_DIRECTORY != 0 && !self.is_link()
    }
}

/// Bytes requested per directory query.
const LIST_BUF_BYTES: usize = 64 << 10;

/// Append the entries of directory `path` (without `.` and `..`) to `out`.
///
/// `GetFileInformationByHandleEx(FileFullDirectoryInfo)` returns up to
/// `LIST_BUF_BYTES` of entries per call, where `read_dir` fetches a few KiB per
/// `FindNextFileW`. On an error the entries read so far are kept.
pub fn list_dir(path: &Path, out: &mut Vec<DirEntry>) -> std::io::Result<()> {
    use std::cell::RefCell;
    use std::os::windows::fs::OpenOptionsExt;
    use std::os::windows::io::AsRawHandle;
    use windows_sys::Win32::Foundation::ERROR_NO_MORE_FILES;
    use windows_sys::Win32::Storage::FileSystem::{
        FILE_FLAG_BACKUP_SEMANTICS, FILE_LIST_DIRECTORY, FILE_SHARE_DELETE, FILE_SHARE_READ,
        FILE_SHARE_WRITE, FileFullDirectoryInfo, GetFileInformationByHandleEx,
    };

    thread_local! {
        // u64 elements keep the 8-byte alignment the entries require.
        static BUF: RefCell<Vec<u64>> = RefCell::new(vec![0; LIST_BUF_BYTES / 8]);
    }

    let dir = std::fs::OpenOptions::new()
        .access_mode(FILE_LIST_DIRECTORY)
        .share_mode(FILE_SHARE_READ | FILE_SHARE_WRITE | FILE_SHARE_DELETE)
        .custom_flags(FILE_FLAG_BACKUP_SEMANTICS)
        .open(path)?;
    BUF.with_borrow_mut(|buf| loop {
        let ok = unsafe {
            GetFileInformationByHandleEx(
                dir.as_raw_handle(),
                FileFullDirectoryInfo,
                buf.as_mut_ptr().cast(),
                LIST_BUF_BYTES as u32,
            )
        };
        if ok == 0 {
            let err = std::io::Error::last_os_error();
            return match err.raw_os_error() {
                Some(code) if code == ERROR_NO_MORE_FILES as i32 => Ok(()),
                _ => Err(err),
            };
        }
        let bytes = unsafe { std::slice::from_raw_parts(buf.as_ptr().cast::<u8>(), LIST_BUF_BYTES) };
        parse_full_dir_info(bytes, out);
    })
}

/// Decode a buffer of chained `FILE_FULL_DIR_INFO` records.
fn parse_full_dir_info(buf: &[u8], out: &mut Vec<DirEntry>) {
    use std::mem::offset_of;
    use windows_sys::Win32::Storage::FileSystem::FILE_FULL_DIR_INFO as Info;

    let u32_at = |o: usize| u32::from_le_bytes(buf[o..o + 4].try_into().unwrap());
    let u64_at = |o: usize| u64::from_le_bytes(buf[o..o + 8].try_into().unwrap());
    let name_off = offset_of!(Info, FileName);
    let mut pos = 0usize;
    loop {
        if pos + name_off > buf.len() {
            return;
        }
        let name_len = u32_at(pos + offset_of!(Info, FileNameLength)) as usize;
        let name_start = pos + name_off;
        let Some(name_bytes) = buf.get(name_start..name_start + name_len) else {
            return;
        };
        let units = name_bytes.as_chunks::<2>().0.iter().map(|&c| u16::from_le_bytes(c));
        let name: String = char::decode_utf16(units)
            .map(|c| c.unwrap_or(char::REPLACEMENT_CHARACTER))
            .collect();
        if name != "." && name != ".." {
            out.push(DirEntry {
                name,
                attrs: u32_at(pos + offset_of!(Info, FileAttributes)),
                // For reparse points the EA size field carries the tag.
                reparse_tag: u32_at(pos + offset_of!(Info, EaSize)),
                size: u64_at(pos + offset_of!(Info, EndOfFile)),
                alloc: u64_at(pos + offset_of!(Info, AllocationSize)),
                modified: crate::model::unix_from_filetime(u64_at(pos + offset_of!(Info, LastWriteTime))),
            });
        }
        let next = u32_at(pos + offset_of!(Info, NextEntryOffset)) as usize;
        if next == 0 {
            return;
        }
        pos += next;
    }
}

/// Whether the process runs with administrator rights (needed for MFT reads).
pub fn is_elevated() -> bool {
    unsafe { windows_sys::Win32::UI::Shell::IsUserAnAdmin() != 0 }
}

/// Start this executable again with a UAC elevation prompt. Returns `false`
/// if the user declined or the launch failed.
pub fn relaunch_elevated(args: &str) -> bool {
    use windows_sys::Win32::UI::Shell::ShellExecuteW;
    let Ok(exe) = std::env::current_exe() else {
        return false;
    };
    let exe = wide_path(&exe);
    let verb = wide("runas");
    let params = wide(args);
    const SW_SHOWNORMAL: i32 = 1;
    let h = unsafe {
        ShellExecuteW(
            std::ptr::null_mut(),
            verb.as_ptr(),
            exe.as_ptr(),
            params.as_ptr(),
            std::ptr::null(),
            SW_SHOWNORMAL,
        )
    };
    // ShellExecute returns a value > 32 on success.
    h as isize > 32
}

/// The user's list separator (Region settings), which Excel splits CSV
/// files on: `;` where the decimal separator is a comma. `,` if it is not
/// a single character.
pub fn list_separator() -> char {
    use windows_sys::Win32::Globalization::{GetLocaleInfoEx, LOCALE_SLIST};
    let mut buf = [0u16; 8];
    let n = unsafe { GetLocaleInfoEx(std::ptr::null(), LOCALE_SLIST, buf.as_mut_ptr(), buf.len() as i32) };
    // `n` counts the terminating NUL.
    match char::decode_utf16(buf[..(n.max(1) - 1) as usize].iter().copied()).collect::<Result<Vec<_>, _>>() {
        Ok(chars) if chars.len() == 1 && !chars[0].is_whitespace() && chars[0] != '"' => chars[0],
        _ => ',',
    }
}

/// HTTPS GET of `path` on `host` (see [`https_stream`]), the body kept in
/// memory and refused past `limit` bytes. Returns the status code and the
/// body.
pub fn https_get(
    host: &str,
    path: &str,
    agent: &str,
    headers: &str,
    timeout_ms: i32,
    limit: usize,
) -> Result<(u32, Vec<u8>), String> {
    let mut body = Vec::new();
    let status = https_stream(host, path, agent, headers, timeout_ms, |chunk| {
        body.extend_from_slice(chunk);
        if body.len() > limit {
            return Err(format!("the answer is larger than {limit} bytes"));
        }
        Ok(())
    })?;
    Ok((status, body))
}

/// HTTPS GET of `path` on `host` through WinHTTP, which brings the system's
/// TLS and proxy settings (no HTTP crate) and follows redirects (a release
/// file on github.com is served from another host); `headers` are extra
/// request lines joined with `\r\n`. Returns the status code; the body,
/// whatever the status, is handed to `body` piece by piece, and an error
/// from `body` (a download cancelled) stops the transfer. Blocks for up to
/// `timeout_ms` per step, so call it off the UI thread. The same function
/// in every app of the family (metalamp's lyrics use it too).
pub fn https_stream(
    host: &str,
    path: &str,
    agent: &str,
    headers: &str,
    timeout_ms: i32,
    mut body: impl FnMut(&[u8]) -> Result<(), String>,
) -> Result<u32, String> {
    use std::ffi::c_void;
    use std::ptr::{null, null_mut};
    use windows_sys::Win32::Networking::WinHttp::*;

    struct Handle(*mut c_void);
    impl Drop for Handle {
        fn drop(&mut self) {
            unsafe { WinHttpCloseHandle(self.0) };
        }
    }
    fn handle(h: *mut c_void) -> Result<Handle, String> {
        if h.is_null() { Err(winhttp_error()) } else { Ok(Handle(h)) }
    }
    fn check(ok: windows_sys::core::BOOL) -> Result<(), String> {
        if ok == 0 { Err(winhttp_error()) } else { Ok(()) }
    }

    let (agent, host, path, headers) = (wide(agent), wide(host), wide(path), wide(headers));
    let verb = wide("GET");
    let t = timeout_ms;
    // Declared in this order, the handles close request first.
    unsafe {
        let session = handle(WinHttpOpen(
            agent.as_ptr(),
            WINHTTP_ACCESS_TYPE_AUTOMATIC_PROXY,
            null(),
            null(),
            0,
        ))?;
        check(WinHttpSetTimeouts(session.0, t, t, t, t))?;
        let connection =
            handle(WinHttpConnect(session.0, host.as_ptr(), INTERNET_DEFAULT_HTTPS_PORT, 0))?;
        let request = handle(WinHttpOpenRequest(
            connection.0,
            verb.as_ptr(),
            path.as_ptr(),
            null(),
            null(),
            null(),
            WINHTTP_FLAG_SECURE,
        ))?;
        // Answers compressed, which WinHTTP unpacks itself (Windows 8.1
        // and later; refused before, then asked plain): on metalamp's
        // machine an answer of LRCLIB's of 47 KB stalled after 25 KB sent
        // plain (HTTPS scanning on the way, it seems) until the timeout,
        // and came whole at once compressed.
        let unpack = WINHTTP_DECOMPRESSION_FLAG_GZIP | WINHTTP_DECOMPRESSION_FLAG_DEFLATE;
        WinHttpSetOption(request.0, WINHTTP_OPTION_DECOMPRESSION, (&raw const unpack).cast(), size_of::<u32>() as u32);
        check(WinHttpSendRequest(
            request.0,
            headers.as_ptr(),
            (headers.len() - 1) as u32,
            null(),
            0,
            0,
            0,
        ))?;
        check(WinHttpReceiveResponse(request.0, null_mut()))?;
        let mut status = 0u32;
        let mut len = size_of::<u32>() as u32;
        check(WinHttpQueryHeaders(
            request.0,
            WINHTTP_QUERY_STATUS_CODE | WINHTTP_QUERY_FLAG_NUMBER,
            null(),
            (&raw mut status).cast(),
            &mut len,
            null_mut(),
        ))?;
        let mut buf = vec![0u8; 64 * 1024];
        loop {
            let mut read = 0u32;
            check(WinHttpReadData(request.0, buf.as_mut_ptr().cast(), buf.len() as u32, &mut read))?;
            if read == 0 {
                break;
            }
            body(&buf[..read as usize])?;
        }
        Ok(status)
    }
}

/// SHA-256 through the system's CNG (bcrypt.dll), fed piece by piece: the
/// update's installer is checked against the digest GitHub gives for it.
pub struct Sha256(windows_sys::Win32::Security::Cryptography::BCRYPT_HASH_HANDLE);

impl Sha256 {
    pub fn new() -> Result<Self, String> {
        use windows_sys::Win32::Security::Cryptography::{BCRYPT_SHA256_ALG_HANDLE, BCryptCreateHash};
        let mut handle = std::ptr::null_mut();
        // The hash object is allocated by CNG (no buffer given); the
        // pseudo-handle of the algorithm needs no BCryptOpenAlgorithmProvider.
        let status = unsafe { BCryptCreateHash(BCRYPT_SHA256_ALG_HANDLE, &mut handle, std::ptr::null_mut(), 0, std::ptr::null(), 0, 0) };
        if status < 0 || handle.is_null() {
            return Err(format!("BCryptCreateHash failed: {status:#x}"));
        }
        Ok(Self(handle))
    }

    pub fn update(&mut self, data: &[u8]) -> Result<(), String> {
        use windows_sys::Win32::Security::Cryptography::BCryptHashData;
        // In pieces that fit a u32, however large `data` is.
        for piece in data.chunks(u32::MAX as usize) {
            let status = unsafe { BCryptHashData(self.0, piece.as_ptr(), piece.len() as u32, 0) };
            if status < 0 {
                return Err(format!("BCryptHashData failed: {status:#x}"));
            }
        }
        Ok(())
    }

    pub fn finish(self) -> Result<[u8; 32], String> {
        use windows_sys::Win32::Security::Cryptography::BCryptFinishHash;
        let mut digest = [0u8; 32];
        let status = unsafe { BCryptFinishHash(self.0, digest.as_mut_ptr(), 32, 0) };
        if status < 0 {
            return Err(format!("BCryptFinishHash failed: {status:#x}"));
        }
        Ok(digest)
    }
}

impl Drop for Sha256 {
    fn drop(&mut self) {
        unsafe { windows_sys::Win32::Security::Cryptography::BCryptDestroyHash(self.0) };
    }
}

/// The last WinHTTP error in words; the system's message table lacks them.
fn winhttp_error() -> String {
    let code = unsafe { windows_sys::Win32::Foundation::GetLastError() };
    match code {
        12002 => "the server did not answer in time".into(),
        12007 => "the server name could not be resolved".into(),
        12029 | 12030 => "the connection to the server failed".into(),
        12175 => "the secure connection failed".into(),
        _ => format!("WinHTTP error {code}"),
    }
}

/// Open `path` in Explorer: a directory is opened itself, a file is shown
/// selected in its parent folder.
pub fn open_in_explorer(path: &str, is_dir: bool) {
    use std::os::windows::process::CommandExt;
    let mut cmd = std::process::Command::new("explorer.exe");
    // raw_arg: Explorer parses its own command line, and std's quoting would
    // escape the trailing backslash of a drive root. Paths cannot contain
    // quotes on Windows, so plain quoting is safe.
    if is_dir {
        cmd.raw_arg(format!("\"{path}\""));
    } else {
        cmd.raw_arg(format!("/select,\"{path}\""));
    }
    if let Err(e) = cmd.spawn() {
        log::warn!("explorer.exe failed for {path}: {e}");
    }
}

/// Move `path` to the Recycle Bin through the shell, which shows its own
/// progress and error dialogs and, for an item that cannot be recycled
/// (too large, a network drive), asks before deleting it for good. Blocks
/// until done, so call it off the UI thread. `Err` says why it stopped;
/// either way, check what is left on disk.
pub fn recycle(path: &str) -> Result<(), String> {
    use windows_sys::Win32::UI::Shell::{
        FO_DELETE, FOF_ALLOWUNDO, FOF_NOCONFIRMATION, FOF_WANTNUKEWARNING, SHFILEOPSTRUCTW,
        SHFileOperationW,
    };
    // pFrom is a list of paths ending with an empty one: two NULs.
    let mut from = wide(path);
    from.push(0);
    let mut op = SHFILEOPSTRUCTW {
        wFunc: FO_DELETE,
        pFrom: from.as_ptr(),
        // Confirmation is the app's own; the shell still warns before a
        // permanent delete.
        fFlags: (FOF_ALLOWUNDO | FOF_NOCONFIRMATION | FOF_WANTNUKEWARNING) as u16,
        ..Default::default()
    };
    let code = unsafe { SHFileOperationW(&mut op) };
    if op.fAnyOperationsAborted != 0 {
        Err("cancelled".into())
    } else if code != 0 {
        Err(format!("error {code:#x}"))
    } else {
        Ok(())
    }
}

/// Show the standard Explorer "Properties" dialog for a file, folder or drive.
/// The dialog runs on its own thread; this returns immediately.
pub fn show_properties(path: &str) -> bool {
    use windows_sys::Win32::UI::Shell::{SHOP_FILEPATH, SHObjectProperties};
    let wpath = wide(path);
    let ok = unsafe {
        SHObjectProperties(
            std::ptr::null_mut(),
            SHOP_FILEPATH as u32,
            wpath.as_ptr(),
            std::ptr::null(),
        )
    };
    ok != 0
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::mem::offset_of;
    use windows_sys::Win32::Storage::FileSystem::FILE_FULL_DIR_INFO as Info;

    /// 2024-01-01 00:00 UTC as a FILETIME, the write time of every entry.
    const JAN_2024: u64 = 133_485_408_000_000_000;

    /// Chain `FILE_FULL_DIR_INFO` records the way the file system does:
    /// 8-byte aligned, the last one with `NextEntryOffset == 0`.
    fn records(entries: &[(&str, u32, u32, u64)]) -> Vec<u8> {
        let mut buf = Vec::new();
        let mut last = 0;
        for &(name, attrs, ea, size) in entries {
            let start = buf.len();
            let name: Vec<u16> = name.encode_utf16().collect();
            let len = offset_of!(Info, FileName) + 2 * name.len();
            buf.resize(start + len.next_multiple_of(8), 0);
            let mut put = |off: usize, bytes: &[u8]| {
                buf[start + off..start + off + bytes.len()].copy_from_slice(bytes)
            };
            put(offset_of!(Info, EndOfFile), &size.to_le_bytes());
            put(offset_of!(Info, LastWriteTime), &JAN_2024.to_le_bytes());
            put(offset_of!(Info, FileAttributes), &attrs.to_le_bytes());
            put(offset_of!(Info, FileNameLength), &(2 * name.len() as u32).to_le_bytes());
            put(offset_of!(Info, EaSize), &ea.to_le_bytes());
            for (i, u) in name.iter().enumerate() {
                put(offset_of!(Info, FileName) + 2 * i, &u.to_le_bytes());
            }
            if start > 0 {
                let next = (start - last) as u32;
                buf[last..last + 4].copy_from_slice(&next.to_le_bytes());
            }
            last = start;
        }
        buf
    }

    #[test]
    fn parses_directory_listing() {
        const DIR: u32 = 0x10;
        const REPARSE: u32 = 0x400;
        const JUNCTION: u32 = 0xA000_0003;
        const APPEXECLINK: u32 = 0x8000_001B;
        let buf = records(&[
            (".", DIR, 0, 0),
            ("..", DIR, 0, 0),
            ("a.txt", 0x20, 0, 5),
            ("Документы", DIR, 0, 0),
            ("link", DIR | REPARSE, JUNCTION, 0),
            ("app.exe", REPARSE, APPEXECLINK, 0),
        ]);
        let mut out = Vec::new();
        parse_full_dir_info(&buf, &mut out);
        let names: Vec<&str> = out.iter().map(|e| e.name.as_str()).collect();
        assert_eq!(names, ["a.txt", "Документы", "link", "app.exe"]);
        assert_eq!(out[0].size, 5);
        assert_eq!(out[0].modified, 1_704_067_200);
        assert!(!out[0].is_dir() && !out[0].is_link());
        assert!(out[1].is_dir() && !out[1].is_link());
        // A junction is a link, not a directory to descend into.
        assert!(out[2].is_link() && !out[2].is_dir());
        // App execution aliases are not name surrogates: plain files.
        assert!(!out[3].is_link() && !out[3].is_dir());
    }

    #[test]
    fn long_paths_get_the_verbatim_prefix() {
        let text = |p: &str| String::from_utf16(&wide_long_path(Path::new(p))[..]).unwrap().trim_end_matches('\0').to_string();
        let deep = "a".repeat(300);
        assert_eq!(text(r"C:\short"), r"C:\short");
        assert_eq!(text(&format!(r"C:\x/{deep}")), format!(r"\\?\C:\x\{deep}"));
        assert_eq!(text(&format!(r"\\srv\share\{deep}")), format!(r"\\?\UNC\srv\share\{deep}"));
        assert_eq!(text(&format!(r"\\?\C:\{deep}")), format!(r"\\?\C:\{deep}"));
        assert_eq!(text(&format!("rel\\{deep}")), format!("rel\\{deep}"));
    }

    /// A sparse file deeper than `MAX_PATH`: its size on disk is found.
    #[test]
    fn compressed_size_of_a_long_path() {
        let mut dir = std::env::temp_dir().join(format!("df_long_{}", std::process::id()));
        let base = dir.clone();
        while dir.as_os_str().len() < MAX_PATH + 20 {
            dir.push("d".repeat(40));
        }
        std::fs::create_dir_all(&dir).unwrap();
        let file = dir.join("f.bin");
        std::fs::write(&file, vec![1u8; 10_000]).unwrap();
        assert_eq!(compressed_size(&file), Some(10_000));
        std::fs::remove_dir_all(&base).unwrap();
    }

    #[test]
    fn truncated_buffer_stops_cleanly() {
        let buf = records(&[("first", 0x20, 0, 1), ("second", 0x20, 0, 2)]);
        let mut out = Vec::new();
        parse_full_dir_info(&buf[..buf.len() - 4], &mut out);
        assert_eq!(out.len(), 1);
    }

    #[test]
    fn sha256_of_known_texts() {
        let hex = |d: [u8; 32]| d.iter().map(|b| format!("{b:02x}")).collect::<String>();
        let empty = super::Sha256::new().unwrap().finish().unwrap();
        assert_eq!(hex(empty), "e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855");
        // Fed in pieces, as a download is.
        let mut hash = super::Sha256::new().unwrap();
        hash.update(b"a").unwrap();
        hash.update(b"bc").unwrap();
        assert_eq!(hex(hash.finish().unwrap()), "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad");
    }
}
