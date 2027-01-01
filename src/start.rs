//! Opening programs, files and folders. Explorer does the starting, like at a click in the Start menu: so
//! a program gets the user's own surroundings instead of Claude's, and no right to come to the front.
use crate::uia::short;
use std::path::{Path, PathBuf};
use std::sync::mpsc::channel;
use std::time::Duration;
use windows::core::*;
use windows::Win32::Foundation::FreeLibrary;
use windows::Win32::Storage::EnhancedStorage::PKEY_Link_TargetParsingPath;
use windows::Win32::System::Com::*;
use windows::Win32::System::LibraryLoader::*;
use windows::Win32::System::Registry::*;
use windows::Win32::System::Variant::*;
use windows::Win32::UI::Shell::*;
use windows::Win32::UI::WindowsAndMessaging::{RT_MANIFEST, SW_SHOWMINNOACTIVE, SW_SHOWNOACTIVATE};

/// Runs something on a thread of the kind that Explorer's objects need. None if it takes too long.
fn aside<T: Send + 'static>(what: impl FnOnce() -> Result<T> + Send + 'static) -> Option<Result<T>> {
    let (send, done) = channel();
    std::thread::spawn(move || unsafe {
        let _ = CoInitializeEx(None, COINIT_APARTMENTTHREADED);
        let _ = send.send(what());
        CoUninitialize();
    });
    done.recv_timeout(Duration::from_secs(8)).ok()
}

/// A text that Windows handed over, which has to be given back.
fn taken(p: PWSTR) -> Result<String> {
    unsafe {
        let s = p.to_string();
        CoTaskMemFree(Some(p.0 as *const _));
        Ok(s?)
    }
}

/// Everything in the Start menu: its name, and what Windows calls it.
fn programs() -> Result<Vec<(String, String)>> {
    unsafe {
        let folder: IShellItem = SHGetKnownFolderItem(&FOLDERID_AppsFolder, KF_FLAG_DEFAULT, None)?;
        let all: IEnumShellItems = folder.BindToHandler(None, &BHID_EnumItems)?;
        let text = |item: &IShellItem, which| taken(item.GetDisplayName(which)?);
        let mut list = vec![];
        loop {
            let mut next = [None];
            let _ = all.Next(&mut next, None);
            let Some(item) = next[0].take() else { return Ok(list) };
            if let (Ok(name), Ok(id)) = (text(&item, SIGDN_NORMALDISPLAY), text(&item, SIGDN_PARENTRELATIVEPARSING)) {
                list.push((name, id));
            }
        }
    }
}

/// The program with this name, or the only one whose name has all these words in it.
fn choose<'a>(all: &'a [(String, String)], wanted: &str) -> std::result::Result<&'a (String, String), String> {
    let wanted = wanted.to_lowercase();
    let wanted = wanted.trim_end_matches(".exe");
    if let Some(one) = all.iter().find(|p| p.0.to_lowercase() == wanted) {
        return Ok(one);
    }
    let names = |list: &[&(String, String)]| list.iter().take(12).map(|p| format!("\"{}\"", short(&p.0, 60))).collect::<Vec<_>>().join(", ");
    let has = |p: &&(String, String), w: &str| p.0.to_lowercase().contains(w);
    let fits: Vec<_> = all.iter().filter(|p| wanted.split_whitespace().all(|w| has(p, w))).collect();
    match fits[..] {
        [one] => Ok(one),
        [] => {
            let near: Vec<_> = all.iter().filter(|p| wanted.split_whitespace().any(|w| w.len() > 2 && has(p, w))).collect();
            let near = if near.is_empty() { String::new() } else { format!(" There's {}.", names(&near)) };
            Err(format!("Nothing in the Start menu is called \"{wanted}\".{near}"))
        }
        _ => Err(format!("Several programs fit \"{wanted}\": {}. Use the whole name.", names(&fits))),
    }
}

/// The shortcut of a program in the Start menu, if it has one. Programs that are opened that way start
/// minimized when asked to.
fn shortcut(name: &str) -> Option<PathBuf> {
    let mut folders: Vec<PathBuf> = ["ProgramData", "APPDATA"].iter().filter_map(std::env::var_os).map(|p| Path::new(&p).join("Microsoft\\Windows\\Start Menu\\Programs")).collect();
    let file = format!("{name}.lnk").to_lowercase();
    while let Some(folder) = folders.pop() {
        for entry in std::fs::read_dir(folder).into_iter().flatten().flatten() {
            if entry.file_type().is_ok_and(|t| t.is_dir()) {
                folders.push(entry.path());
            } else if entry.file_name().to_string_lossy().to_lowercase() == file {
                return Some(entry.path());
            }
        }
    }
    None
}

/// A text in the registry.
fn registered(root: HKEY, key: &str, name: &str) -> Option<String> {
    let (mut text, mut bytes) = ([0u16; 1024], 2048);
    let read = unsafe { RegGetValueW(root, &HSTRING::from(key), &HSTRING::from(name), RRF_RT_REG_SZ, None, Some(text.as_mut_ptr() as *mut _), Some(&mut bytes)) };
    read.is_ok().then(|| String::from_utf16_lossy(&text[..(bytes / 2).saturating_sub(1) as usize]))
}

/// A number among the user's settings in the registry.
pub fn setting(key: &str, name: &str) -> Option<u32> {
    let (mut n, mut bytes) = (0u32, 4);
    let read = unsafe { RegGetValueW(HKEY_CURRENT_USER, &HSTRING::from(key), &HSTRING::from(name), RRF_RT_REG_DWORD, None, Some(&mut n as *mut _ as *mut _), Some(&mut bytes)) };
    read.is_ok().then_some(n)
}

/// Whether something on this PC opens addresses that start like this, for example "ms-settings:".
fn opens(scheme: &str) -> bool {
    !scheme.is_empty() && !scheme.contains('\\') && registered(HKEY_CLASSES_ROOT, scheme, "URL Protocol").is_some()
}

/// The program the user has for something: for "https", or for files with an ending like ".pdf". Windows' own
/// function for this once didn't return, so this looks it up directly.
fn opener(of: &str) -> Option<String> {
    let place = if of.starts_with('.') { "CurrentVersion\\Explorer\\FileExts" } else { "Shell\\Associations\\UrlAssociations" };
    let choice = |k: &&str| registered(HKEY_CURRENT_USER, &format!("Software\\Microsoft\\Windows\\{place}\\{of}\\{k}"), "ProgId");
    let id = ["UserChoiceLatest\\ProgId", "UserChoice"].iter().find_map(choice).or_else(|| registered(HKEY_CLASSES_ROOT, of, ""))?;
    let command = registered(HKEY_CLASSES_ROOT, &format!("{id}\\shell\\open\\command"), "")?;
    let path = command.strip_prefix('"')?.split('"').next()?;
    Path::new(path).is_file().then(|| path.into())
}

/// A page in a browser window of its own. Without that it would become a tab in the window the user is in.
fn in_browser(browser: String, page: &str) -> (String, String) {
    (browser, format!("--new-window \"{page}\""))
}

/// Where a shortcut or an entry of the Start menu leads.
fn target(of: &str) -> Option<String> {
    let of = HSTRING::from(of);
    aside(move || unsafe { taken(SHCreateItemFromParsingName::<_, _, IShellItem2>(&of, None)?.GetString(&PKEY_Link_TargetParsingPath)?) })?.ok()
}

/// What a program tells Windows about itself.
fn manifest(program: &str) -> Option<String> {
    unsafe {
        let file = LoadLibraryExW(&HSTRING::from(program), None, LOAD_LIBRARY_AS_DATAFILE | LOAD_LIBRARY_AS_IMAGE_RESOURCE).ok()?;
        let found = FindResourceW(Some(file), PCWSTR(1 as _), RT_MANIFEST);
        let size = SizeofResource(Some(file), found) as usize;
        let text = LoadResource(Some(file), found).ok().map(|r| LockResource(r) as *const u8).filter(|p| !p.is_null()).map(|p| std::slice::from_raw_parts(p, size));
        let text = text.map(|t| String::from_utf8_lossy(t).replace('\0', ""));
        let _ = FreeLibrary(file);
        text
    }
}

/// Whether this runs with administrator rights. Windows mostly asks the user for them, over the whole screen.
fn needs_admin(what: &str) -> bool {
    let ends = |s: &str, with: &str| s.to_lowercase().ends_with(with);
    let is_link = ends(what, ".lnk");
    if is_link && std::fs::read(what).is_ok_and(|b| b.get(0x15).is_some_and(|flags| flags & 0x20 != 0)) {
        return true; // "Run as administrator" is ticked in the shortcut
    }
    let program = if is_link || what.starts_with("shell:") { target(what).unwrap_or_default() } else { what.into() };
    if ends(&program, ".msc") || ends(&program, ".reg") {
        return true; // the programs that open these ask for it
    }
    let ticked = |root| registered(root, "Software\\Microsoft\\Windows NT\\CurrentVersion\\AppCompatFlags\\Layers", &program).is_some_and(|s| s.contains("RUNASADMIN"));
    let asks = || manifest(&program).is_some_and(|m| ["requireAdministrator", "highestAvailable", "autoElevate"].iter().any(|w| m.contains(w)));
    ends(&program, ".exe") && (ticked(HKEY_CURRENT_USER) || ticked(HKEY_LOCAL_MACHINE) || asks())
}

/// What Explorer has to open for a program's name, a path or an address, and what goes with it. Not for things
/// that Windows would put an error or a question on the user's screen for.
pub fn find(asked: &str) -> std::result::Result<(String, String), String> {
    let found = look_up(asked)?;
    if needs_admin(&found.0) {
        return Err(format!("\"{asked}\" needs administrator rights. Windows would ask the user for them over their whole screen, and nothing you do would work in its window. Leave opening it to the user."));
    }
    Ok(found)
}

fn look_up(asked: &str) -> std::result::Result<(String, String), String> {
    let path = Path::new(asked);
    if path.is_absolute() {
        if !path.exists() {
            return Err(format!("There's no \"{asked}\"."));
        }
        let program = path.extension().filter(|_| path.is_file()).and_then(|e| opener(&format!(".{}", e.to_string_lossy())));
        return Ok(match program {
            Some(p) if opener("https").is_some_and(|b| b.eq_ignore_ascii_case(&p)) => in_browser(p, asked),
            // Without the last backslash, Windows would rather start "games.exe" than open the folder "games" next to it.
            _ if path.is_dir() => (format!("{}\\", asked.trim_end_matches(['\\', '/'])), String::new()),
            _ => (asked.into(), String::new()),
        });
    }
    if let Some((scheme, _)) = asked.split_once(':') {
        if ["http", "https"].contains(&scheme.to_lowercase().as_str()) {
            if asked.contains(|c: char| c == '"' || c.is_whitespace()) {
                return Err("That address has a space or a quotation mark in it.".into());
            }
            return Ok(in_browser(opener("https").ok_or("It's not clear which browser the user has. Open it by its name.")?, asked));
        }
        if opens(scheme) {
            return Ok((asked.into(), String::new()));
        }
    }
    let all = aside(programs).ok_or("The Start menu isn't answering.")?.map_err(|e| e.message())?;
    let (name, id) = choose(&all, asked)?;
    if id.starts_with("http://") || id.starts_with("https://") {
        return look_up(id); // a link to a website
    }
    let place = shortcut(name).map_or(format!("shell:AppsFolder\\{id}"), |p| p.to_string_lossy().into_owned());
    Ok((place, String::new()))
}

/// Lets Explorer open something, minimized if the program goes along with that.
pub fn start((what, with): (String, String)) -> std::result::Result<(), String> {
    // Explorer forgets how large a folder's window should be when that opens minimized.
    let how = if Path::new(&what).is_dir() { SW_SHOWNOACTIVATE } else { SW_SHOWMINNOACTIVE };
    let done = aside(move || unsafe {
        let none = VARIANT::default();
        let windows: IShellWindows = CoCreateInstance(&ShellWindows, None, CLSCTX_ALL)?;
        let desktop = windows.FindWindowSW(&number(CSIDL_DESKTOP as i32), &none, SWC_DESKTOP, &mut 0, SWFO_NEEDDISPATCH)?;
        let browser: IShellBrowser = desktop.cast::<IServiceProvider>()?.QueryService(&SID_STopLevelBrowser)?;
        let view: IDispatch = browser.QueryActiveShellView()?.GetItemObject(SVGIO_BACKGROUND)?;
        let shell: IShellDispatch2 = view.cast::<IShellFolderViewDual>()?.Application()?.cast()?;
        shell.ShellExecute(&BSTR::from(what), &text(&with), &none, &none, &number(how.0))
    });
    // It can take longer when Windows asks the user something first.
    done.unwrap_or(Ok(())).map_err(|e| format!("Windows couldn't open it: {}", e.message()))
}

fn text(s: &str) -> VARIANT {
    let mut x = VARIANT::default();
    unsafe {
        (*x.Anonymous.Anonymous).vt = VT_BSTR;
        (*x.Anonymous.Anonymous).Anonymous.bstrVal = std::mem::ManuallyDrop::new(BSTR::from(s));
    }
    x
}

fn number(v: i32) -> VARIANT {
    let mut x = VARIANT::default();
    unsafe {
        (*x.Anonymous.Anonymous).vt = VT_I4;
        (*x.Anonymous.Anonymous).Anonymous.lVal = v;
    }
    x
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_name_finds_its_program() {
        let all: Vec<(String, String)> = [("Firefox", "F"), ("Firefox Private Browsing", "P"), ("Steam", "S"), ("Steam Support Center", "C"), ("Visual Studio Code", "V")].map(|(a, b)| (a.into(), b.into())).into();
        let id = |wanted| choose(&all, wanted).unwrap().1.as_str();
        assert_eq!((id("firefox"), id("Steam.exe"), id("studio code")), ("F", "S", "V"));
        assert_eq!(choose(&all, "fire").unwrap_err(), "Several programs fit \"fire\": \"Firefox\", \"Firefox Private Browsing\". Use the whole name.");
        assert_eq!(choose(&all, "steam library").unwrap_err(), "Nothing in the Start menu is called \"steam library\". There's \"Steam\", \"Steam Support Center\".");
        assert_eq!(choose(&all, "gimp").unwrap_err(), "Nothing in the Start menu is called \"gimp\".");
    }

    #[test]
    fn only_things_that_exist_are_opened() {
        assert_eq!(find("C:\\Windows").unwrap().0, "C:\\Windows\\");
        assert_eq!(find("C:\\").unwrap().0, "C:\\");
        assert!(find("C:\\no such folder").is_err());
        assert!(find("https://example.com/a b").is_err());
        assert!(find("https://example.com/").is_ok_and(|w| w.0.ends_with(".exe") && w.1 == "--new-window \"https://example.com/\""));
        assert!(find("ms-settings:display").is_ok());
        assert!(find("no-such-thing-here:1").is_err());
        assert!(find("\\\\").is_err());
    }

    #[test]
    fn programs_that_ask_for_administrator_rights_are_left_to_the_user() {
        for (what, asks) in [("regedit.exe", true), ("System32\\taskmgr.exe", true), ("System32\\services.msc", true), ("System32\\charmap.exe", false), ("explorer.exe", false), ("win.ini", false)] {
            let what = format!("{}\\{what}", std::env::var("SystemRoot").unwrap());
            assert_eq!(needs_admin(&what), asks, "{what}");
        }
        assert!(find("Registry Editor").unwrap_err().contains("administrator"));
        assert!(find("Character Map").is_ok());
    }
}
