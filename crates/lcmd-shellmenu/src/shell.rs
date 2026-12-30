//! The calls of the Windows shell. The only module with `unsafe` code; each
//! block says why it is sound. What Windows hands out is owned by a type that
//! gives it back when it goes out of scope, on every path.
//!
//! Everything runs on the main thread, a single-threaded apartment, as the
//! shell's extensions expect.

use std::cell::{Cell, RefCell};
use std::ffi::c_void;
use std::io::Write as _;
use std::os::windows::io::AsRawHandle as _;
use std::time::{Duration, Instant};

use lcmd_shellmenu::protocol::{Anchor, Kind, Message, Request, Trouble};
use lcmd_shellmenu::rules::{Foreground, ForegroundWatch, Keyboard, LOOK_EVERY, Quiet, WAIT_STEP};
use windows::Win32::Foundation::{
    HANDLE, HANDLE_FLAG_INHERIT, HANDLE_FLAGS, HWND, LPARAM, LRESULT, POINT, SetHandleInformation,
    WPARAM,
};
use windows::Win32::Graphics::Gdi::ClientToScreen;
use windows::Win32::System::Com::CoTaskMemFree;
use windows::Win32::System::DataExchange::GetClipboardSequenceNumber;
use windows::Win32::System::Ole::{OleFlushClipboard, OleInitialize, OleUninitialize};
use windows::Win32::System::Threading::{
    GetCurrentProcess, GetProcessIoCounters, IO_COUNTERS, TerminateProcess,
};
use windows::Win32::UI::Input::KeyboardAndMouse::{
    GetAsyncKeyState, GetKeyboardState, SetKeyboardState, VIRTUAL_KEY, VK_LBUTTON, VK_RBUTTON,
};
use windows::Win32::UI::Shell::Common::ITEMIDLIST;
use windows::Win32::UI::Shell::{
    CMF_EXPLORE, CMF_NORMAL, CMIC_MASK_PTINVOKE, CMINVOKECOMMANDINFOEX, IContextMenu,
    IContextMenu2, IContextMenu3, ILFindLastID, IShellFolder, SHBindToObject, SHBindToParent,
    SHGetNameFromIDList, SHParseDisplayName, SIGDN_PARENTRELATIVEPARSING,
};
use windows::Win32::UI::WindowsAndMessaging::{
    CreatePopupMenu, CreateWindowExW, DefWindowProcW, DestroyMenu, DestroyWindow, DispatchMessageW,
    EndMenu, EnumWindows, GetCursorPos, GetForegroundWindow, GetMenuItemCount,
    GetWindowThreadProcessId, HMENU, IsWindow, IsWindowVisible, KillTimer, MSG,
    MsgWaitForMultipleObjects, PM_REMOVE, PeekMessageW, PostMessageW, QS_ALLINPUT,
    RegisterClassExW, SW_SHOWNORMAL, SetForegroundWindow, SetTimer, TPM_RETURNCMD, TPM_RIGHTBUTTON,
    TrackPopupMenuEx, TranslateMessage, WINDOW_EX_STYLE, WM_DRAWITEM, WM_ENTERIDLE,
    WM_INITMENUPOPUP, WM_MEASUREITEM, WM_MENUCHAR, WM_NULL, WM_TIMER, WNDCLASSEXW, WS_POPUP,
};
use windows::core::{BOOL, Interface as _, PCSTR, PCWSTR, w};

/// The command numbers the shell may use in the menu; 0 means "no choice".
const FIRST_COMMAND: u32 = 1;
const LAST_COMMAND: u32 = 0x7fff;
/// `CMIC_MASK_UNICODE`: the wide members of the structure count. The `windows`
/// crate does not have it.
const MASK_UNICODE: u32 = 0x4000;
/// The timer of the owner window that looks after the open menu.
const TIMER: usize = 1;
/// How long a mouse button may still be down when the menu is ready.
const RELEASE_LIMIT: Duration = Duration::from_secs(5);
/// How long the libraries of other programs may take to clean up at the end.
const CLEANUP_LIMIT: Duration = Duration::from_secs(10);

/// What went wrong, for [`Message::Failed`]. The number, not the error of the
/// `windows` crate: that can hold a COM object, which must not outlive the
/// apartment.
type Failure = (Trouble, u32);

/// The whole program: one request, one menu, one command.
pub fn run() {
    keep_output_to_ourselves();
    let Ok(request) = Request::read(&mut std::io::stdin().lock()) else {
        say(Message::Failed(Trouble::Request, 0));
        return;
    };
    if let Err((trouble, code)) = Apartment::enter()
        .map_err(no_menu)
        .and_then(|_apartment| show(&request))
    {
        say(Message::Failed(trouble, code));
    }
}

/// Tells lcmd, which may be gone: the command goes on all the same.
fn say(message: Message) {
    let mut output = std::io::stdout().lock();
    let _ = output.write_all(message.encode().as_bytes());
    let _ = output.flush();
}

/// The last word, said before the objects of the shell are released: that runs
/// code of other programs once more, which may hang or crash. Neither
/// matters then, but the process must not stay for ever.
fn say_last(message: Message) {
    say(message);
    std::thread::spawn(|| {
        std::thread::sleep(CLEANUP_LIMIT);
        // SAFETY: the pseudo handle of this process is always valid; nothing
        // of it is needed any more.
        unsafe {
            let _ = TerminateProcess(GetCurrentProcess(), 0);
        }
    });
}

fn code(error: &windows::core::Error) -> u32 {
    u32::from_ne_bytes(error.code().0.to_ne_bytes())
}

/// The shell does not find what the menu is for.
#[allow(clippy::needless_pass_by_value)] // For `map_err`.
fn not_found(error: windows::core::Error) -> Failure {
    (Trouble::Items, code(&error))
}

/// The shell has the files but no menu.
#[allow(clippy::needless_pass_by_value)] // For `map_err`.
fn no_menu(error: windows::core::Error) -> Failure {
    (Trouble::Menu, code(&error))
}

/// A program started from the menu must not inherit the pipe to lcmd, which
/// would then not notice the end of this one.
fn keep_output_to_ourselves() {
    let output = HANDLE(std::io::stdout().as_raw_handle());
    if !output.is_invalid() {
        // SAFETY: the handle is this process's standard output, which stays open;
        // only its inheritance flag is changed.
        unsafe {
            let _ = SetHandleInformation(output, HANDLE_FLAG_INHERIT.0, HANDLE_FLAGS(0));
        }
    }
}

/// COM and OLE of the main thread.
struct Apartment;

impl Apartment {
    fn enter() -> windows::core::Result<Self> {
        // SAFETY: called once, first thing on the main thread; undone in `drop`.
        unsafe { OleInitialize(None) }.map(|()| Self)
    }
}

impl Drop for Apartment {
    fn drop(&mut self) {
        // SAFETY: matches `OleInitialize` on this thread, and every COM object
        // is gone: they live in `show`. What Copy put on the clipboard is
        // handed to Windows first, so that it survives this process.
        unsafe {
            let _ = OleFlushClipboard();
            OleUninitialize();
        }
    }
}

/// An item of the shell: an absolute item list from `SHParseDisplayName`.
struct Item(*mut ITEMIDLIST);

impl Item {
    /// The item at `path`, as it is written: nothing resolves it first, so a
    /// link stays the link.
    fn parse(path: &[u16]) -> windows::core::Result<Self> {
        let path = terminated(path);
        let mut item = std::ptr::null_mut();
        // SAFETY: `path` ends with a zero and `item` is a place for the result;
        // both live through the call.
        unsafe { SHParseDisplayName(PCWSTR(path.as_ptr()), None, &raw mut item, 0, None)? };
        Ok(Self(item))
    }

    /// The item relative to its folder: a part of `self`, valid as long.
    fn relative(&self) -> *const ITEMIDLIST {
        // SAFETY: `self.0` is a complete item list from the shell.
        unsafe { ILFindLastID(self.0) }
    }

    /// Whether the shell took the name for the file it stands for. Two names
    /// that differ only in case can be two files in one folder.
    fn is_named(&self, name: &[u16]) -> bool {
        // SAFETY: `self.0` is a complete item list. The text is ours to free, ends
        // with a zero, and is copied before it is freed.
        let found = unsafe {
            let Ok(text) = SHGetNameFromIDList(self.0, SIGDN_PARENTRELATIVEPARSING) else {
                return false;
            };
            let found = text.as_wide().to_vec();
            CoTaskMemFree(Some(text.as_ptr().cast_const().cast()));
            found
        };
        // The part after the last backslash: some folders answer with a path.
        found.rsplit(|unit| *unit == u16::from(b'\\')).next() == Some(name)
    }
}

impl Drop for Item {
    fn drop(&mut self) {
        // SAFETY: the shell allocated the list for the caller to free, and only
        // `self` has it.
        unsafe { CoTaskMemFree(Some(self.0.cast_const().cast())) };
    }
}

fn terminated(text: &[u16]) -> Vec<u16> {
    text.iter().copied().chain([0]).collect()
}

/// The menu the shell and its extensions fill.
struct Menu(HMENU);

impl Menu {
    fn new() -> windows::core::Result<Self> {
        // SAFETY: no arguments; destroyed in `drop`.
        unsafe { CreatePopupMenu() }.map(Self)
    }
}

impl Drop for Menu {
    fn drop(&mut self) {
        // SAFETY: the menu is ours and no window uses it. Its submenus go too.
        unsafe {
            let _ = DestroyMenu(self.0);
        }
    }
}

/// The invisible window that owns the menu and the dialogs of its commands. It
/// is never lcmd's: a window of another process as the owner would tie the
/// input of the two together, and a helper that hangs would stop lcmd.
struct Owner(HWND);

impl Owner {
    fn new(at: POINT) -> windows::core::Result<Self> {
        let class = WNDCLASSEXW {
            cbSize: size_of::<WNDCLASSEXW>().try_into().unwrap_or_default(),
            lpfnWndProc: Some(window_procedure),
            lpszClassName: w!("LcmdShellMenuOwner"),
            ..Default::default()
        };
        // SAFETY: the class is complete, its strings are static, and the window
        // procedure has the signature Windows calls. The window is destroyed in
        // `drop`, on this thread.
        unsafe {
            if RegisterClassExW(&raw const class) == 0 {
                return Err(windows::core::Error::from_thread());
            }
            CreateWindowExW(
                WINDOW_EX_STYLE::default(),
                class.lpszClassName,
                w!("lcmd"),
                WS_POPUP,
                at.x,
                at.y,
                0,
                0,
                None,
                None,
                None,
                None,
            )
        }
        .map(Self)
    }
}

impl Drop for Owner {
    fn drop(&mut self) {
        // SAFETY: the window is ours and this is its thread.
        unsafe {
            let _ = DestroyWindow(self.0);
        }
    }
}

/// The extension interface that fills and draws submenus on demand.
#[derive(Clone)]
enum Submenus {
    Third(IContextMenu3),
    Second(IContextMenu2),
}

thread_local! {
    /// For the window procedure while the menu is open.
    static SUBMENUS: RefCell<Option<Submenus>> = const { RefCell::new(None) };
    static WATCH: RefCell<ForegroundWatch> = RefCell::default();
    static SHOWN: Cell<bool> = const { Cell::new(false) };
    static GAVE_UP: Cell<bool> = const { Cell::new(false) };
}

/// Says "shown" once.
fn say_shown() {
    if !SHOWN.replace(true) {
        say(Message::Shown);
    }
}

extern "system" fn window_procedure(
    window: HWND,
    message: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    match message {
        WM_INITMENUPOPUP | WM_DRAWITEM | WM_MEASUREITEM | WM_MENUCHAR => {
            // Not borrowed during the call, which can come back here.
            let submenus = SUBMENUS.with_borrow(Clone::clone);
            // SAFETY: the message is passed on as Windows sent it, to an object of
            // this thread that the clone keeps alive.
            let handled = unsafe {
                match submenus {
                    Some(Submenus::Third(menu)) => {
                        let mut result = LRESULT(0);
                        menu.HandleMenuMsg2(message, wparam, lparam, Some(&raw mut result))
                            .ok()
                            .map(|()| result)
                    }
                    Some(Submenus::Second(menu)) if message != WM_MENUCHAR => menu
                        .HandleMenuMsg(message, wparam, lparam)
                        .ok()
                        .map(|()| LRESULT(0)),
                    _ => None,
                }
            };
            if let Some(result) = handled {
                return result;
            }
        }
        // Sent when the menu is on the screen and waits for the user.
        WM_ENTERIDLE => say_shown(),
        WM_TIMER if wparam.0 == TIMER => {
            look_after_menu(window);
            return LRESULT(0);
        }
        _ => {}
    }
    // SAFETY: the arguments are the ones Windows called this with.
    unsafe { DefWindowProcW(window, message, wparam, lparam) }
}

/// Without the foreground the menu gets no keys, and a click elsewhere does
/// not close it.
fn look_after_menu(owner: HWND) {
    // SAFETY: no arguments; the handle is only compared and asked for its process.
    let foreground = unsafe { GetForegroundWindow() };
    if foreground.is_invalid() {
        // Between two windows.
        return;
    }
    match WATCH.with_borrow_mut(|watch| watch.look(is_ours(foreground))) {
        Foreground::Keep => {}
        // SAFETY: `owner` is the window this was called for.
        Foreground::Ask => unsafe {
            let _ = SetForegroundWindow(owner);
        },
        decision @ (Foreground::Leave | Foreground::GiveUp) => {
            GAVE_UP.set(decision == Foreground::GiveUp);
            // SAFETY: no arguments; ends the menu of this thread.
            unsafe {
                let _ = EndMenu();
            }
        }
    }
}

fn is_ours(window: HWND) -> bool {
    let mut process = 0;
    // SAFETY: any handle may be asked about, and `process` is a place for the
    // answer; it stays 0 for a window that is gone.
    unsafe { GetWindowThreadProcessId(window, Some(&raw mut process)) };
    process == std::process::id()
}

/// lcmd's window, if it is still there.
fn window_of(anchor: Anchor) -> Option<HWND> {
    let Anchor::Window { handle, .. } = anchor else {
        return None;
    };
    let handle = isize::try_from(handle).ok()?.cast_unsigned();
    let window = HWND(std::ptr::with_exposed_provenance_mut(handle));
    // SAFETY: Windows checks the handle, which is only used as one.
    unsafe { IsWindow(Some(window)) }
        .as_bool()
        .then_some(window)
}

/// Where the menu opens, in pixels of the screen.
fn screen_point(anchor: Anchor) -> POINT {
    if let Anchor::Window { x, y, .. } = anchor
        && let Some(window) = window_of(anchor)
    {
        let mut point = POINT { x, y };
        // SAFETY: Windows checks the handle, and `point` is a place for the
        // answer.
        if unsafe { ClientToScreen(window, &raw mut point) }.as_bool() {
            return point;
        }
    }
    let mut point = POINT::default();
    // SAFETY: `point` is a place for the answer; it stays 0, 0 on failure.
    unsafe {
        let _ = GetCursorPos(&raw mut point);
    }
    point
}

/// The menu object of the shell for the request.
fn context_menu(request: &Request, owner: HWND) -> Result<IContextMenu, Failure> {
    let items = request
        .paths()
        .iter()
        .map(|path| Item::parse(path))
        .collect::<windows::core::Result<Vec<_>>>()
        .map_err(not_found)?;
    let first = items
        .first()
        .ok_or_else(|| not_found(windows::core::Error::empty()))?;
    match request.kind() {
        Kind::Background => {
            // SAFETY: `first` is a complete item list that outlives both calls, and
            // `owner` a window of this thread.
            unsafe {
                let folder: IShellFolder =
                    SHBindToObject(None, first.0, None).map_err(not_found)?;
                folder.CreateViewObject(owner).map_err(no_menu)
            }
        }
        Kind::Items => {
            let separator = u16::from(b'\\');
            for (item, path) in items.iter().zip(request.paths()) {
                let name = path.rsplit(|unit| *unit == separator).next();
                if !name.is_some_and(|name| item.is_named(name)) {
                    return Err(not_found(windows::core::Error::empty()));
                }
            }
            let children: Vec<_> = items.iter().map(Item::relative).collect();
            // SAFETY: the request holds items of one folder, so the folder of the
            // first is that of all; `children` are parts of `items`, which outlive
            // both calls.
            unsafe {
                let folder: IShellFolder = SHBindToParent(first.0, None).map_err(not_found)?;
                folder
                    .GetUIObjectOf(owner, &children, None)
                    .map_err(no_menu)
            }
        }
    }
}

/// Shows the menu, runs the choice and waits until its work is over. Says
/// everything but a failure itself.
fn show(request: &Request) -> Result<(), Failure> {
    let at = screen_point(request.anchor());
    let owner = Owner::new(at).map_err(no_menu)?;
    let shell = context_menu(request, owner.0)?;
    let menu = Menu::new().map_err(no_menu)?;
    let flags = match request.kind() {
        Kind::Items => CMF_NORMAL | CMF_EXPLORE,
        Kind::Background => CMF_NORMAL,
    };
    // SAFETY: the menu is ours and empty. Without `CMF_CANRENAME`: a rename
    // needs a list view, which there is none of.
    let filled = unsafe {
        shell
            .QueryContextMenu(menu.0, 0, FIRST_COMMAND, LAST_COMMAND, flags)
            .ok()
            .map(|()| GetMenuItemCount(Some(menu.0)))
    }
    .map_err(no_menu)?;
    if filled <= 0 {
        return Err(no_menu(windows::core::Error::empty()));
    }
    let Some(offset) = choose(&shell, &menu, &owner, at) else {
        if GAVE_UP.get() {
            say_last(Message::Failed(Trouble::Foreground, 0));
        } else {
            say_shown();
            say_last(Message::Closed);
        }
        return Ok(());
    };
    say_shown();
    say(Message::Chosen);
    let clipboard = clipboard_state();
    let result = invoke(&shell, request, &owner, at, offset);
    // The objects stay as well: the work may still use them.
    wait_until_quiet(&owner, request.anchor(), clipboard);
    say_last(match result {
        Ok(()) => Message::Done,
        Err(error) => Message::Failed(Trouble::Command, code(&error)),
    });
    Ok(())
}

/// Opens the menu; the chosen command, counted from 0.
fn choose(shell: &IContextMenu, menu: &Menu, owner: &Owner, at: POINT) -> Option<usize> {
    let submenus = shell
        .cast::<IContextMenu3>()
        .map(Submenus::Third)
        .or_else(|_| shell.cast::<IContextMenu2>().map(Submenus::Second))
        .ok();
    SUBMENUS.set(submenus);
    wait_for_release();
    forget_buttons();
    // SAFETY: the window and the menu are ours and live through the calls. The
    // timer goes before the window does.
    let command = unsafe {
        let _ = SetForegroundWindow(owner.0);
        let every = LOOK_EVERY.as_millis().try_into().unwrap_or(100);
        SetTimer(Some(owner.0), TIMER, every, None);
        let command = TrackPopupMenuEx(
            menu.0,
            (TPM_RETURNCMD | TPM_RIGHTBUTTON).0,
            at.x,
            at.y,
            owner.0,
            None,
        );
        let _ = KillTimer(Some(owner.0), TIMER);
        // As the documentation of the call asks for: else the next click
        // somewhere may go astray.
        let _ = PostMessageW(Some(owner.0), WM_NULL, WPARAM(0), LPARAM(0));
        command
    };
    SUBMENUS.set(None);
    // With `TPM_RETURNCMD` the "yes or no" is the number of the command.
    let command = u32::try_from(command.0).ok()?;
    usize::try_from(command.checked_sub(FIRST_COMMAND)?).ok()
}

/// The menu is asked for when the button goes down. Were it open when the
/// button comes up, that could choose an entry.
fn wait_for_release() {
    let begun = Instant::now();
    while (is_down(VK_LBUTTON) || is_down(VK_RBUTTON)) && begun.elapsed() < RELEASE_LIMIT {
        handle_messages(Duration::from_millis(10));
    }
}

/// Whether a key or button is down now, whatever this thread was told of it.
fn is_down(key: VIRTUAL_KEY) -> bool {
    // SAFETY: only reads the state of a key.
    unsafe { GetAsyncKeyState(key.0.into()) < 0 }
}

/// This thread began while the button of the right click was down, and only
/// lcmd was told that it came up. A menu ignores all keys, Escape as well,
/// as long as its thread takes a button for pressed.
fn forget_buttons() {
    let mut keys = [0; 256];
    // SAFETY: `keys` has the size both calls ask for. Only what this thread
    // believes is changed.
    unsafe {
        if GetKeyboardState(&mut keys).is_ok() {
            for button in [VK_LBUTTON, VK_RBUTTON] {
                if !is_down(button) {
                    keys[usize::from(button.0)] = 0;
                }
            }
            let _ = SetKeyboardState(&keys);
        }
    }
}

fn invoke(
    shell: &IContextMenu,
    request: &Request,
    owner: &Owner,
    at: POINT,
    offset: usize,
) -> windows::core::Result<()> {
    let folder = terminated(request.folder());
    let info = CMINVOKECOMMANDINFOEX {
        cbSize: size_of::<CMINVOKECOMMANDINFOEX>()
            .try_into()
            .unwrap_or_default(),
        fMask: MASK_UNICODE | CMIC_MASK_PTINVOKE,
        hwnd: owner.0,
        // A number in place of a text, as the call allows below 65536.
        lpVerb: PCSTR(std::ptr::without_provenance(offset)),
        lpVerbW: PCWSTR(std::ptr::without_provenance(offset)),
        lpDirectoryW: PCWSTR(folder.as_ptr()),
        nShow: SW_SHOWNORMAL.0,
        ptInvoke: at,
        ..Default::default()
    };
    // SAFETY: the structure says by its size that it is the longer form of the
    // one the call names; it and `folder`, which ends with a zero, live through
    // the call. `offset` came from the menu this object filled.
    unsafe { shell.InvokeCommand((&raw const info).cast()) }
}

/// `clipboard`: its state before the command.
fn wait_until_quiet(owner: &Owner, anchor: Anchor, clipboard: u32) {
    let begun = Instant::now();
    let mut quiet = Quiet::default();
    let mut keyboard = Keyboard::default();
    loop {
        let (now, has_window) = (begun.elapsed(), has_window());
        if keyboard.is_over(now, has_window, clipboard_state() != clipboard) {
            give_keyboard_back(owner, anchor);
        }
        if quiet.look(now, has_window, transferred()) {
            return;
        }
        handle_messages(WAIT_STEP);
    }
}

/// Puts lcmd's window in the foreground if the invisible one of the menu is
/// there: not if the user is in another window by now.
fn give_keyboard_back(owner: &Owner, anchor: Anchor) {
    // SAFETY: no arguments; the handle is only compared.
    if unsafe { GetForegroundWindow() } == owner.0
        && let Some(window) = window_of(anchor)
    {
        // SAFETY: Windows checks the handle.
        unsafe {
            let _ = SetForegroundWindow(window);
        }
    }
}

/// A number that changes with each change of the clipboard.
fn clipboard_state() -> u32 {
    // SAFETY: no arguments; only reads a counter.
    unsafe { GetClipboardSequenceNumber() }
}

/// Waits up to `limit` for messages and handles those that came.
fn handle_messages(limit: Duration) {
    let limit = limit.as_millis().try_into().unwrap_or(100);
    let mut message = MSG::default();
    // SAFETY: `message` is a place for each message of this thread, which is
    // passed on unchanged.
    unsafe {
        MsgWaitForMultipleObjects(None, false, limit, QS_ALLINPUT);
        while PeekMessageW(&raw mut message, None, 0, 0, PM_REMOVE).as_bool() {
            let _ = TranslateMessage(&raw const message);
            DispatchMessageW(&raw const message);
        }
    }
}

/// Whether any window of this process is visible, of whichever thread.
fn has_window() -> bool {
    extern "system" fn look(window: HWND, found: LPARAM) -> BOOL {
        // SAFETY: the handle is one Windows is listing.
        let visible = unsafe { IsWindowVisible(window) }.as_bool();
        if visible && is_ours(window) {
            let found: *mut c_void = std::ptr::with_exposed_provenance_mut(found.0.cast_unsigned());
            // SAFETY: the address of the variable below, which lives through
            // `EnumWindows`, the only caller, on the same thread.
            unsafe { *found.cast::<bool>() = true };
            return false.into();
        }
        true.into()
    }
    let mut found = false;
    let place = (&raw mut found).expose_provenance().cast_signed();
    // SAFETY: `look` has the signature Windows calls and gets the address of
    // `found`, which outlives the call. A stopped listing is reported as an error.
    unsafe {
        let _ = EnumWindows(Some(look), LPARAM(place));
    }
    found
}

/// The bytes this process has read and written.
fn transferred() -> u64 {
    let mut counters = IO_COUNTERS::default();
    // SAFETY: the pseudo handle of this process is always valid, and `counters`
    // is a place for the answer; it stays 0 on failure.
    unsafe {
        let _ = GetProcessIoCounters(GetCurrentProcess(), &raw mut counters);
    }
    counters
        .ReadTransferCount
        .saturating_add(counters.WriteTransferCount)
}
