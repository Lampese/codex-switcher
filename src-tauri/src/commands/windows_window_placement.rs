use crate::commands::windows_native::image_path;
use std::io;
use std::os::windows::io::{AsRawHandle, FromRawHandle, OwnedHandle};
use std::time::{Duration, Instant};
use windows_sys::Win32::{
    Foundation::{HWND, LPARAM, WAIT_TIMEOUT},
    System::Threading::{
        OpenProcess, WaitForSingleObject, PROCESS_QUERY_LIMITED_INFORMATION, PROCESS_SYNCHRONIZE,
    },
    UI::WindowsAndMessaging::{
        EnumWindows, GetForegroundWindow, GetWindow, GetWindowLongW, GetWindowPlacement,
        GetWindowTextLengthW, GetWindowThreadProcessId, IsWindowVisible, SetWindowPlacement,
        GWL_EXSTYLE, GWL_STYLE, GW_OWNER, SW_SHOWMAXIMIZED, SW_SHOWMINIMIZED, SW_SHOWNORMAL,
        WINDOWPLACEMENT, WPF_ASYNCWINDOWPLACEMENT, WPF_RESTORETOMAXIMIZED, WS_EX_TOOLWINDOW,
        WS_MAXIMIZEBOX, WS_THICKFRAME,
    },
};

#[derive(Clone, Copy)]
pub(super) struct WindowPlacement(WINDOWPLACEMENT);

pub(super) struct WindowProcess {
    pid: u32,
    handle: OwnedHandle,
}

impl WindowProcess {
    pub(super) fn open(pid: u32, executable: &str) -> io::Result<Self> {
        let handle = unsafe {
            OpenProcess(
                PROCESS_QUERY_LIMITED_INFORMATION | PROCESS_SYNCHRONIZE,
                0,
                pid,
            )
        };
        if handle.is_null() {
            return Err(io::Error::last_os_error());
        }
        // Owning the handle keeps the kernel from recycling this PID while we inspect windows.
        let handle = unsafe { OwnedHandle::from_raw_handle(handle) };
        let image = image_path(handle.as_raw_handle()).ok_or_else(io::Error::last_os_error)?;
        if !image.eq_ignore_ascii_case(executable) {
            return Err(io::Error::other("the process executable no longer matches"));
        }
        Ok(Self { pid, handle })
    }

    fn main_window(&self) -> Option<MainWindow> {
        main_window(self.pid, unsafe { GetForegroundWindow() })
    }

    pub(super) fn capture(&self) -> Option<WindowPlacement> {
        self.main_window().map(|window| window.placement)
    }
}

impl WindowPlacement {
    pub(super) fn for_reopen(mut self, keep_minimized: bool) -> Self {
        if !keep_minimized && self.0.showCmd == SW_SHOWMINIMIZED as u32 {
            self.0.showCmd = if self.0.flags & WPF_RESTORETOMAXIMIZED != 0 {
                SW_SHOWMAXIMIZED as u32
            } else {
                SW_SHOWNORMAL as u32
            };
            self.0.flags &= !WPF_RESTORETOMAXIMIZED;
        }
        self
    }

    fn matches(self, other: Self) -> bool {
        let rect = |p: WINDOWPLACEMENT| {
            let r = p.rcNormalPosition;
            (r.left, r.top, r.right, r.bottom)
        };
        self.0.showCmd == other.0.showCmd
            && self.0.flags & WPF_RESTORETOMAXIMIZED == other.0.flags & WPF_RESTORETOMAXIMIZED
            && rect(self.0) == rect(other.0)
    }
}

struct PlacementRestore {
    process: WindowProcess,
    desired: WindowPlacement,
    observation: Option<MainWindow>,
    submitted: Option<HWND>,
}

impl PlacementRestore {
    fn poll(&mut self) -> io::Result<bool> {
        if unsafe { WaitForSingleObject(self.process.handle.as_raw_handle(), 0) } != WAIT_TIMEOUT {
            return Err(io::Error::other(
                "the reopened process is no longer available",
            ));
        }
        if let Some(window) = self.submitted {
            // An asynchronous request was accepted. Observe its result without moving the
            // window again if startup or the user has already repositioned it.
            return Ok(window_pid(window) == self.process.pid
                && read_placement(window).is_some_and(|actual| self.desired.matches(actual)));
        }
        let Some(window) = self.process.main_window() else {
            return Ok(self.observation.is_some());
        };
        let Some(first) = &self.observation else {
            self.observation = Some(window);
            return Ok(false);
        };
        // A different window or placement may reflect a user action. Stop rather
        // than treating the new position as another startup sample.
        if first.handle != window.handle
            || !first.placement.matches(window.placement)
            || self.desired.matches(window.placement)
            || window_pid(window.handle) != self.process.pid
            || !read_placement(window.handle).is_some_and(|latest| first.placement.matches(latest))
        {
            return Ok(true);
        }
        let mut placement = self.desired.0;
        placement.flags |= WPF_ASYNCWINDOWPLACEMENT;
        if unsafe { SetWindowPlacement(window.handle, &placement) } == 0 {
            return Err(io::Error::last_os_error());
        }
        self.submitted = Some(window.handle);
        Ok(false)
    }
}

pub(super) fn restore_windows(
    placements: Vec<(WindowProcess, WindowPlacement)>,
    deadline: Instant,
) -> Vec<u32> {
    let mut pending: Vec<_> = placements
        .into_iter()
        .map(|(process, desired)| PlacementRestore {
            process,
            desired,
            observation: None,
            submitted: None,
        })
        .collect();

    loop {
        let remaining = deadline.saturating_duration_since(Instant::now());
        if pending.is_empty() || remaining.is_zero() {
            return pending.iter().map(|restore| restore.process.pid).collect();
        }
        pending.retain_mut(|restore| match restore.poll() {
            Ok(done) => !done,
            Err(error) => {
                eprintln!(
                    "Could not restore Codex window placement for PID {}: {error}",
                    restore.process.pid
                );
                false
            }
        });
        if !pending.is_empty() {
            let remaining = deadline.saturating_duration_since(Instant::now());
            std::thread::sleep(remaining.min(Duration::from_millis(250)));
        }
    }
}

struct MainWindow {
    handle: HWND,
    placement: WindowPlacement,
    area: i64,
}

fn window_pid(window: HWND) -> u32 {
    let mut pid = 0;
    unsafe { GetWindowThreadProcessId(window, &mut pid) };
    pid
}

fn read_placement(window: HWND) -> Option<WindowPlacement> {
    let mut placement = WINDOWPLACEMENT {
        length: size_of::<WINDOWPLACEMENT>() as u32,
        ..Default::default()
    };
    (unsafe { GetWindowPlacement(window, &mut placement) } != 0)
        .then_some(WindowPlacement(placement))
}

fn main_window(pid: u32, foreground: HWND) -> Option<MainWindow> {
    struct Search {
        pid: u32,
        foreground: HWND,
        best: Option<MainWindow>,
    }

    unsafe extern "system" fn inspect(window: HWND, data: LPARAM) -> i32 {
        // EnumWindows invokes the callback synchronously with our stack-local search.
        let search = unsafe { &mut *(data as *mut Search) };
        if window_pid(window) != search.pid
            || unsafe { IsWindowVisible(window) } == 0
            || !unsafe { GetWindow(window, GW_OWNER) }.is_null()
            || unsafe { GetWindowLongW(window, GWL_EXSTYLE) } as u32 & WS_EX_TOOLWINDOW != 0
            || unsafe { GetWindowLongW(window, GWL_STYLE) } as u32
                & (WS_THICKFRAME | WS_MAXIMIZEBOX)
                == 0
            || unsafe { GetWindowTextLengthW(window) } == 0
        {
            return 1;
        }

        if let Some(placement) = read_placement(window) {
            let normal = placement.0.rcNormalPosition;
            let width = i64::from(normal.right) - i64::from(normal.left);
            let height = i64::from(normal.bottom) - i64::from(normal.top);
            let area = width.saturating_mul(height);
            if width > 0
                && height > 0
                && (window == search.foreground
                    || search
                        .best
                        .as_ref()
                        .is_none_or(|best| best.handle != search.foreground && area > best.area))
            {
                search.best = Some(MainWindow {
                    handle: window,
                    placement,
                    area,
                });
            }
        }
        1
    }

    let mut search = Search {
        pid,
        foreground,
        best: None,
    };
    unsafe { EnumWindows(Some(inspect), (&mut search as *mut Search) as LPARAM) };
    search.best
}

#[cfg(test)]
mod tests {
    use super::super::{
        closed_desktops, restore_window_placements, take_desktops, with_window_placements,
        CapturedDesktop, DesktopTarget, ReopenTicket,
    };
    use super::*;
    use std::ptr::null_mut;
    use std::sync::Mutex;
    use std::time::Duration;
    use windows_sys::Win32::{
        Foundation::HWND,
        UI::WindowsAndMessaging::{
            CreateWindowExW, DestroyWindow, GetWindowPlacement, ShowWindow, SW_MINIMIZE,
            WS_CAPTION, WS_EX_NOACTIVATE, WS_OVERLAPPEDWINDOW, WS_POPUP, WS_VISIBLE,
        },
    };

    // Window enumeration sees every test window in this process.
    static WINDOW_TEST_LOCK: Mutex<()> = Mutex::new(());

    struct TestWindow(HWND);

    impl TestWindow {
        fn new(style: u32, bounds: [i32; 4]) -> Self {
            let class: Vec<u16> = "STATIC\0".encode_utf16().collect();
            let title: Vec<u16> = "Switcher placement test\0".encode_utf16().collect();
            let [left, top, width, height] = bounds;
            let hwnd = unsafe {
                CreateWindowExW(
                    WS_EX_NOACTIVATE,
                    class.as_ptr(),
                    title.as_ptr(),
                    style,
                    left,
                    top,
                    width,
                    height,
                    null_mut(),
                    null_mut(),
                    null_mut(),
                    null_mut(),
                )
            };
            assert!(!hwnd.is_null(), "failed to create a placement test window");
            Self(hwnd)
        }

        fn placement(&self) -> (u32, [i32; 4]) {
            let mut placement = WINDOWPLACEMENT {
                length: size_of::<WINDOWPLACEMENT>() as u32,
                ..Default::default()
            };
            assert_ne!(unsafe { GetWindowPlacement(self.0, &mut placement) }, 0);
            let rect = placement.rcNormalPosition;
            (
                placement.showCmd,
                [rect.left, rect.top, rect.right, rect.bottom],
            )
        }
    }

    impl Drop for TestWindow {
        fn drop(&mut self) {
            unsafe { DestroyWindow(self.0) };
        }
    }

    #[test]
    fn minimized_windows_reopen_visibly() {
        for (flags, show) in [
            (0, SW_SHOWNORMAL),
            (WPF_RESTORETOMAXIMIZED, SW_SHOWMAXIMIZED),
        ] {
            let saved = WindowPlacement(WINDOWPLACEMENT {
                showCmd: SW_SHOWMINIMIZED as u32,
                flags,
                ..Default::default()
            });
            assert!(saved.matches(saved.for_reopen(true)));
            let restored = saved.for_reopen(false);
            assert_eq!(restored.0.showCmd, show as u32);
            assert_eq!(restored.0.flags & WPF_RESTORETOMAXIMIZED, 0);
        }
    }

    #[test]
    fn skips_restore_when_a_window_moves_or_minimizes_before_submission() {
        let _guard = WINDOW_TEST_LOCK.lock().unwrap();
        let pid = std::process::id();
        let executable = std::env::current_exe().unwrap();
        let style = WS_OVERLAPPEDWINDOW | WS_VISIBLE;
        let large = TestWindow::new(style, [40, 50, 520, 360]);
        let small = TestWindow::new(style, [90, 85, 280, 200]);
        assert_eq!(main_window(pid, small.0).unwrap().handle, small.0);
        assert_eq!(main_window(pid, null_mut()).unwrap().handle, large.0);
        let desired = read_placement(large.0).unwrap();
        drop(large);

        for minimize in [false, true] {
            let mut restore = PlacementRestore {
                process: WindowProcess::open(pid, &executable.to_string_lossy()).unwrap(),
                desired,
                observation: None,
                submitted: None,
            };
            assert!(!restore.poll().unwrap());
            let initial = small.placement();
            if minimize {
                unsafe { ShowWindow(small.0, SW_MINIMIZE) };
            } else {
                let mut moved = read_placement(small.0).unwrap().0;
                moved.rcNormalPosition.left += 25;
                moved.rcNormalPosition.right += 25;
                assert_ne!(unsafe { SetWindowPlacement(small.0, &moved) }, 0);
            }
            let changed = small.placement();
            assert_ne!(changed, initial);
            assert!(restore.poll().unwrap());
            assert!(restore.submitted.is_none());
            assert_eq!(small.placement(), changed);
        }
    }

    #[test]
    fn restores_normal_bounds_and_maximized_state_to_replacement_window() {
        let _guard = WINDOW_TEST_LOCK.lock().unwrap();
        let pid = std::process::id();
        let executable = std::env::current_exe()
            .unwrap()
            .to_string_lossy()
            .into_owned();
        let window_process = || WindowProcess::open(pid, &executable).unwrap();
        assert!(WindowProcess::open(pid, r"C:\some-other-process.exe").is_err());
        let splash = TestWindow::new(WS_POPUP | WS_CAPTION | WS_VISIBLE, [0, 0, 800, 600]);
        let hidden = TestWindow::new(WS_OVERLAPPEDWINDOW, [0, 0, 800, 600]);
        assert!(window_process().capture().is_none());
        assert!(WindowProcess::open(u32::MAX, &executable).is_err());

        for (show, keep_minimized) in [
            (SW_SHOWNORMAL, true),
            (SW_SHOWMAXIMIZED, true),
            (SW_MINIMIZE, false),
            (SW_MINIMIZE, true),
        ] {
            let original = TestWindow::new(WS_OVERLAPPEDWINDOW | WS_VISIBLE, [40, 50, 520, 360]);
            if show == SW_MINIMIZE {
                unsafe { ShowWindow(original.0, SW_SHOWMAXIMIZED) };
            }
            unsafe { ShowWindow(original.0, show) };
            let mut expected = original.placement();
            let expected_show = if show == SW_MINIMIZE {
                SW_SHOWMINIMIZED
            } else {
                show
            };
            assert_eq!(expected.0, expected_show as u32);

            let mut desktop =
                CapturedDesktop::new(pid, DesktopTarget::WindowsExecutable(executable.clone()));
            desktop.windows_executable = executable.clone();
            let desktops = closed_desktops(with_window_placements(vec![desktop]), &[pid]);
            let mut ticket = Some(ReopenTicket {
                token: "test".into(),
                created_at: Instant::now(),
                desktops,
            });
            let desktops = take_desktops(&mut ticket, "test").unwrap();
            let saved = desktops[0]
                .window_placement
                .expect("the reopen ticket should retain main window placement");
            drop(original);
            assert_eq!(
                restore_windows(
                    vec![(window_process(), saved)],
                    Instant::now() + Duration::from_millis(20)
                ),
                vec![pid]
            );

            let replacement = TestWindow::new(WS_OVERLAPPEDWINDOW | WS_VISIBLE, [95, 85, 280, 200]);
            let startup = replacement.placement();
            assert_ne!(startup, expected);
            let mut reopened = CapturedDesktop::new(
                pid,
                DesktopTarget::WindowsExecutable(r"C:\different\Codex.exe".into()),
            );
            reopened.windows_executable = executable.clone();
            restore_window_placements(&desktops, std::slice::from_ref(&reopened), keep_minimized);
            assert_eq!(replacement.placement(), startup);

            reopened.target = DesktopTarget::WindowsExecutable(executable.clone());
            restore_window_placements(&desktops, &[reopened], keep_minimized);
            if show == SW_MINIMIZE && !keep_minimized {
                expected.0 = if saved.0.flags & WPF_RESTORETOMAXIMIZED != 0 {
                    SW_SHOWMAXIMIZED as u32
                } else {
                    SW_SHOWNORMAL as u32
                };
            }
            assert_eq!(replacement.placement(), expected);
            if keep_minimized {
                assert!(saved.matches(read_placement(replacement.0).unwrap()));
            }
        }

        assert_eq!(splash.placement().0, SW_SHOWNORMAL as u32);
        assert_eq!(hidden.placement().0, SW_SHOWNORMAL as u32);
    }
}
