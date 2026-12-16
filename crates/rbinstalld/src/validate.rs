//! Argument validation: the `checkArgument*` / `ENFORCE_*` macros of `InstalldNativeService.cpp`
//! and `is_valid_filename` / `is_valid_package_name` of `utils.cpp`.
//!
//! Which exception each failure maps to is part of the contract (the Java `Installer` turns any of
//! them into an `InstallerException`, but a caller can tell them apart):
//!
//! * malformed uuid / package name / path / file name / app id -> `EX_ILLEGAL_ARGUMENT`
//! * caller is neither root nor the expected uid -> `EX_SECURITY`
//! * `userId` out of range -> service specific error (`error("userId invalid: N")`, errno code)

use rbbinder::Status;

use crate::ids::*;

pub type Res<T> = Result<T, Status>;

/// `exception(code, msg)`.
pub fn exception(code: i32, msg: impl Into<String>) -> Status {
    Status::Exception { code, message: msg.into() }
}

pub fn illegal_argument(msg: impl Into<String>) -> Status {
    Status::illegal_argument(msg)
}

/// `error(msg)` with an explicit errno-like code (`error(const std::string&)` uses `errno`).
pub fn error_code(code: i32, msg: impl Into<String>) -> Status {
    Status::service_specific(code, msg)
}

/// `error(msg)` from an `io::Error` (its raw errno, `EIO` if it has none).
pub fn error_io(e: &std::io::Error, msg: impl Into<String>) -> Status {
    Status::service_specific(e.raw_os_error().unwrap_or(libc::EIO), msg)
}

/// `is_valid_filename`: non-empty, not `.`/`..`, no slash.
pub fn is_valid_filename(name: &str) -> bool {
    !(name.is_empty() || name == "." || name == ".." || name.contains('/'))
}

/// `is_valid_package_name` (borrowed from `PackageParser.java`): dot separated segments starting
/// with a letter (letters, digits, `_` after), then an optional `-`/`=` suffix of
/// `[A-Za-z0-9_=-]`. Like the C++ it accepts a name without any dot (`front` only fails for an
/// empty name or one ending in `.`); the Java side validates the name properly.
pub fn is_valid_package_name(name: &str) -> bool {
    let b = name.as_bytes();
    let mut front = true;
    let mut i = 0;
    while i < b.len() && b[i] != b'-' {
        let c = b[i];
        if c.is_ascii_alphabetic() {
            front = false;
        } else if !front && (c.is_ascii_digit() || c == b'_') {
            // continue
        } else if c == b'.' {
            front = true;
        } else {
            return false;
        }
        i += 1;
    }
    if front {
        return false; // "Missing separator" (also: empty, or ends with '.')
    }
    b[i..].iter().all(|&c| c.is_ascii_alphanumeric() || c == b'_' || c == b'-' || c == b'=')
}

/// `checkUid(expected)`: the caller must be `expected` or root.
pub fn check_uid(caller: u32, expected: u32) -> Res<()> {
    if caller == expected || caller == AID_ROOT {
        Ok(())
    } else {
        Err(exception(
            rbbinder::status::EX_SECURITY,
            format!("UID {caller} is not expected UID {expected}"),
        ))
    }
}

/// `checkArgumentUuid`: null or a valid file name.
pub fn check_uuid(uuid: Option<&str>) -> Res<()> {
    match uuid {
        Some(u) if !is_valid_filename(u) => Err(illegal_argument(format!("UUID {u} is malformed"))),
        _ => Ok(()),
    }
}

/// `checkArgumentUuidTestOrNull`: null or the literal `TEST` (snapshot calls).
pub fn check_uuid_test_or_null(uuid: Option<&str>) -> Res<()> {
    match uuid {
        Some(u) if u != crate::layout::TEST_UUID => Err(illegal_argument(format!(
            "UUID must be null or \"{}\", got: {u}",
            crate::layout::TEST_UUID
        ))),
        _ => Ok(()),
    }
}

/// `checkArgumentPackageName`.
pub fn check_package_name(pkg: &str) -> Res<()> {
    if is_valid_package_name(pkg) {
        Ok(())
    } else {
        Err(illegal_argument(format!("Package name {pkg} is malformed")))
    }
}

/// `checkArgumentPath`: absolute, no `/../` component, no NUL or newline.
pub fn check_path(path: &str) -> Res<()> {
    if path.is_empty() {
        return Err(illegal_argument("Missing path"));
    }
    if !path.starts_with('/') {
        return Err(illegal_argument(format!("Path {path} is relative")));
    }
    if format!("{path}/").contains("/../") {
        return Err(illegal_argument(format!("Path {path} is shady")));
    }
    if path.chars().any(|c| c == '\0' || c == '\n') {
        return Err(illegal_argument(format!("Path {path} is malformed")));
    }
    Ok(())
}

pub fn check_path_opt(path: Option<&str>) -> Res<()> {
    path.map_or(Ok(()), check_path)
}

/// `checkArgumentFileName`.
pub fn check_file_name(name: &str) -> Res<()> {
    if name.is_empty() {
        return Err(illegal_argument("Missing name"));
    }
    if name.chars().any(|c| c == '\0' || c == '\n' || c == '/') {
        return Err(illegal_argument(format!("Name {name} is malformed")));
    }
    Ok(())
}

/// `checkArgumentAppId`.
pub fn check_app_id(app_id: i32) -> Res<()> {
    if (FIRST_APPLICATION_UID..=LAST_APPLICATION_UID).contains(&app_id) {
        Ok(())
    } else {
        Err(illegal_argument(format!("appId {app_id} is outside of the range")))
    }
}

/// `ENFORCE_VALID_USER`: `static_cast<uid_t>(userId) >= max / AID_USER_OFFSET` is an error. (The
/// C++ `error()` reports the stale `errno`; we report `EINVAL`.)
pub fn check_user(user_id: i32) -> Res<()> {
    if (user_id as u32) >= u32::MAX / AID_USER_OFFSET {
        Err(error_code(libc::EINVAL, format!("userId invalid: {user_id}")))
    } else {
        Ok(())
    }
}

/// `ENFORCE_VALID_USER_OR_NULL`: `USER_NULL` (-10000) is also fine.
pub fn check_user_or_null(user_id: i32) -> Res<()> {
    if user_id == USER_NULL { Ok(()) } else { check_user(user_id) }
}

#[cfg(test)]
mod tests {
    use super::*;
    use rbbinder::status::*;

    #[test]
    fn filenames() {
        assert!(is_valid_filename("a.b"));
        assert!(!is_valid_filename(""));
        assert!(!is_valid_filename("."));
        assert!(!is_valid_filename(".."));
        assert!(!is_valid_filename("a/b"));
        assert!(is_valid_filename("...")); // only the exact names are special
    }

    #[test]
    fn package_names() {
        for ok in [
            "com.example", "com.example.app", "a.b", "A.B", "com.a1.b_2", "com.example-1", "com.example-abc==",
            "com.android.vending", "a.b-", "a.b-1_2=3",
            // bug-compatible: only an empty name or one ending in '.' lacks the "separator"
            "com", ".com", "com..a", "a-b",
        ] {
            assert!(is_valid_package_name(ok), "{ok}");
        }
        for bad in [
            "", "com.", "1com.a", "com.1a", "_a.b", "com.a b", "com/a.b", "com.a-b/c",
            "com.exa$mple", "-a.b", "com.a-b!", "..", "a.b.",
        ] {
            assert!(!is_valid_package_name(bad), "{bad}");
        }
    }

    #[test]
    fn uid_check_allows_root_and_the_expected_uid() {
        assert!(check_uid(0, AID_SYSTEM).is_ok());
        assert!(check_uid(1000, AID_SYSTEM).is_ok());
        let e = check_uid(10123, AID_SYSTEM).unwrap_err();
        assert_eq!(e.exception_code(), Some(EX_SECURITY));
        assert_eq!(e.to_string(), "exception -1: UID 10123 is not expected UID 1000");
    }

    #[test]
    fn argument_checks_map_to_illegal_argument() {
        assert!(check_uuid(None).is_ok());
        assert!(check_uuid(Some("6ab2-1234")).is_ok());
        assert_eq!(check_uuid(Some("a/b")).unwrap_err().exception_code(), Some(EX_ILLEGAL_ARGUMENT));
        assert!(check_uuid_test_or_null(Some("TEST")).is_ok());
        assert!(check_uuid_test_or_null(None).is_ok());
        assert!(check_uuid_test_or_null(Some("x")).is_err());
        assert_eq!(check_package_name("not a package!").unwrap_err().exception_code(), Some(EX_ILLEGAL_ARGUMENT));
        assert!(check_package_name("a.b").is_ok());
        assert!(check_path("/a/b").is_ok());
        for bad in ["", "a/b", "/a/../b", "/a/..", "/a\nb", "/a\0b"] {
            assert_eq!(check_path(bad).unwrap_err().exception_code(), Some(EX_ILLEGAL_ARGUMENT), "{bad:?}");
        }
        assert!(check_path("/a/..b/c").is_ok());
        assert!(check_path_opt(None).is_ok());
        assert!(check_file_name("primary.prof").is_ok());
        assert!(check_file_name("a/b").is_err());
        assert!(check_file_name("").is_err());
        assert!(check_app_id(10000).is_ok());
        assert!(check_app_id(19999).is_ok());
        assert!(check_app_id(9999).is_err());
        assert!(check_app_id(20000).is_err());
    }

    #[test]
    fn user_checks_are_service_specific() {
        assert!(check_user(0).is_ok());
        assert!(check_user(42948).is_ok());
        assert!(check_user(42949).is_err());
        let e = check_user(-1).unwrap_err();
        assert_eq!(e.exception_code(), Some(EX_SERVICE_SPECIFIC));
        assert!(check_user(USER_NULL).is_err());
        assert!(check_user_or_null(USER_NULL).is_ok());
        assert!(check_user_or_null(-1).is_err());
    }
}
