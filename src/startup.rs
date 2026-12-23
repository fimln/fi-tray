use windows::Win32::Foundation::{ERROR_FILE_NOT_FOUND, ERROR_SUCCESS};
use windows::Win32::System::LibraryLoader::GetModuleFileNameW;
use windows::Win32::System::Registry::{
    HKEY_CURRENT_USER, REG_DWORD, REG_SZ, RRF_RT_REG_DWORD, RRF_RT_REG_SZ, RegDeleteKeyValueW, RegGetValueW,
    RegSetKeyValueW,
};
use windows::core::{PCWSTR, w};

const RUN_KEY: PCWSTR = w!(r"Software\Microsoft\Windows\CurrentVersion\Run");
const RUN_ENTRY: PCWSTR = w!("fi-tray");

const SETTINGS_KEY: PCWSTR = w!(r"Software\fi-tray");
const LANG_VALUE: PCWSTR = w!("Language");
const NO_SLEEP_VALUE: PCWSTR = w!("NoSleep");

pub fn is_enabled() -> bool {
    // SAFETY: Static NUL-terminated UTF-16 registry key/value names with no output buffer.
    let err = unsafe { RegGetValueW(HKEY_CURRENT_USER, RUN_KEY, RUN_ENTRY, RRF_RT_REG_SZ, None, None, None) };
    err == ERROR_SUCCESS
}

pub fn toggle() -> bool {
    if is_enabled() {
        // SAFETY: Static NUL-terminated UTF-16 registry key/value names.
        let err = unsafe { RegDeleteKeyValueW(HKEY_CURRENT_USER, RUN_KEY, RUN_ENTRY) };
        return err == ERROR_SUCCESS || err == ERROR_FILE_NOT_FOUND;
    }

    let mut buf = [0u16; 32768];
    // SAFETY: `buf` is a valid writable UTF-16 buffer for the current module path.
    let len = unsafe { GetModuleFileNameW(None, &mut buf) } as usize;
    let Some(path) = buf.get(..len).filter(|s| !s.is_empty() && len < buf.len()) else {
        return false;
    };
    let quoted = quote_wide_path(path);
    let bytes = (quoted.len() * size_of::<u16>()) as u32;
    // SAFETY: `quoted` is NUL-terminated UTF-16 and `bytes` matches its byte length.
    let err = unsafe {
        RegSetKeyValueW(
            HKEY_CURRENT_USER,
            RUN_KEY,
            RUN_ENTRY,
            REG_SZ.0,
            Some(quoted.as_ptr().cast()),
            bytes,
        )
    };
    err == ERROR_SUCCESS
}

fn quote_wide_path(path: &[u16]) -> Vec<u16> {
    let mut out = Vec::with_capacity(path.len() + 3);
    out.push(b'"' as u16);
    out.extend_from_slice(path);
    out.push(b'"' as u16);
    out.push(0);
    out
}

pub fn load_no_sleep() -> bool {
    load_bool_setting(SETTINGS_KEY, NO_SLEEP_VALUE)
}

pub fn save_no_sleep(enabled: bool) {
    let _ = save_bool_setting(SETTINGS_KEY, NO_SLEEP_VALUE, enabled);
}

fn load_bool_setting(subkey: PCWSTR, value_name: PCWSTR) -> bool {
    let mut val = 0u32;
    let mut bytes = size_of_val(&val) as u32;
    // SAFETY: `val` is writable for `bytes` bytes; `subkey` and `value_name` are NUL-terminated UTF-16.
    let err = unsafe {
        RegGetValueW(
            HKEY_CURRENT_USER,
            subkey,
            value_name,
            RRF_RT_REG_DWORD,
            None,
            Some((&mut val as *mut u32).cast()),
            Some(&mut bytes),
        )
    };
    err == ERROR_SUCCESS && val != 0
}

fn save_bool_setting(subkey: PCWSTR, value_name: PCWSTR, enabled: bool) -> bool {
    let val = u32::from(enabled);
    // SAFETY: `val` is a valid u32 for the call duration; `subkey` and `value_name` are NUL-terminated UTF-16.
    let err = unsafe {
        RegSetKeyValueW(
            HKEY_CURRENT_USER,
            subkey,
            value_name,
            REG_DWORD.0,
            Some((&val as *const u32).cast()),
            size_of_val(&val) as u32,
        )
    };
    err == ERROR_SUCCESS
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Language {
    Indonesian,
    English,
}

impl Language {
    pub fn load() -> Self {
        let mut buf = [0u16; 8];
        let mut bytes = size_of_val(&buf) as u32;
        // SAFETY: `buf` is writable for `bytes` bytes; names are static NUL-terminated UTF-16.
        let err = unsafe {
            RegGetValueW(
                HKEY_CURRENT_USER,
                SETTINGS_KEY,
                LANG_VALUE,
                RRF_RT_REG_SZ,
                None,
                Some(buf.as_mut_ptr().cast()),
                Some(&mut bytes),
            )
        };
        if err == ERROR_SUCCESS && buf.starts_with(&[b'e' as u16, b'n' as u16, 0]) {
            Self::English
        } else {
            Self::Indonesian
        }
    }

    pub fn switch(&mut self) {
        let (next, code): (Self, [u16; 3]) = match self {
            Self::Indonesian => (Self::English, [b'e' as u16, b'n' as u16, 0]),
            Self::English => (Self::Indonesian, [b'i' as u16, b'd' as u16, 0]),
        };
        // SAFETY: `code` is a NUL-terminated UTF-16 string valid for the call duration.
        let _ = unsafe {
            RegSetKeyValueW(
                HKEY_CURRENT_USER,
                SETTINGS_KEY,
                LANG_VALUE,
                REG_SZ.0,
                Some(code.as_ptr().cast()),
                size_of_val(&code) as u32,
            )
        };
        *self = next;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn quotes_and_terminates_path() -> Result<(), Box<dyn std::error::Error>> {
        let raw: Vec<u16> = r"D:\Projects\fi-tray\dist\fi-tray.exe".encode_utf16().collect();
        let quoted = quote_wide_path(&raw);
        let body = quoted.get(..quoted.len().saturating_sub(1)).ok_or("missing body")?;
        let text = String::from_utf16_lossy(body);
        assert_eq!(text, r#""D:\Projects\fi-tray\dist\fi-tray.exe""#);
        assert_eq!(quoted.last().copied(), Some(0));
        Ok(())
    }

    #[test]
    fn persists_bool_setting_in_registry() {
        use windows::Win32::System::Registry::RegDeleteKeyW;

        let subkey_wide: Vec<u16> = format!("Software\\fi-tray-test-{}", std::process::id())
            .encode_utf16()
            .chain(std::iter::once(0))
            .collect();
        let subkey = PCWSTR(subkey_wide.as_ptr());

        assert!(!load_bool_setting(subkey, NO_SLEEP_VALUE));
        assert!(save_bool_setting(subkey, NO_SLEEP_VALUE, true));
        assert!(load_bool_setting(subkey, NO_SLEEP_VALUE));
        assert!(save_bool_setting(subkey, NO_SLEEP_VALUE, false));
        assert!(!load_bool_setting(subkey, NO_SLEEP_VALUE));

        // SAFETY: Deletes the temporary test subkey created above.
        unsafe {
            let _ = RegDeleteKeyW(HKEY_CURRENT_USER, subkey);
        }
    }
}
