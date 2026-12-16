//! Kernel command line / bootconfig import (`androidboot.*` -> `ro.boot.*`) and the
//! `ExportKernelBootProps` table of init's `property_service.cpp`.
//!
//! Parsers follow AOSP `system/core/fs_mgr/libfstab/boot_config.cpp`
//! (`ImportKernelCmdlineFromString`, `ImportBootconfigFromString`).

/// `ImportKernelCmdlineFromString`: `key=value` pieces split on spaces outside double quotes
/// (quotes are removed; an unbalanced quote is fine; `key` alone means an empty value).
pub fn parse_kernel_cmdline(cmdline: &str) -> Vec<(String, String)> {
    let c = cmdline.trim().as_bytes();
    let mut out = Vec::new();
    let mut base = 0usize;
    loop {
        let mut found = Some(base);
        // skip quoted spans
        loop {
            let from = found.unwrap();
            found = c[from.min(c.len())..].iter().position(|&b| b == b' ' || b == b'"').map(|i| i + from);
            match found {
                Some(f) if c[f] == b'"' => {
                    match c[f + 1..].iter().position(|&b| b == b'"') {
                        Some(i) => found = Some(f + 1 + i + 1),
                        None => {
                            found = None; // unbalanced quote: the rest is one piece
                            break;
                        }
                    }
                }
                _ => break,
            }
        }
        let end = found.unwrap_or(c.len());
        let piece: Vec<u8> = c[base.min(end)..end].iter().copied().filter(|&b| b != b'"').collect();
        let piece = String::from_utf8_lossy(&piece).into_owned();
        match piece.find('=') {
            None => {
                if !piece.is_empty() {
                    out.push((piece, String::new()));
                }
            }
            Some(eq) => out.push((piece[..eq].to_string(), piece[eq + 1..].to_string())),
        }
        match found {
            None => break,
            Some(f) => base = f + 1,
        }
    }
    out
}

/// `ImportBootconfigFromString`: lines of `key = "v1", "v2"` as printed by `/proc/bootconfig`.
pub fn parse_bootconfig(bootconfig: &str) -> Vec<(String, String)> {
    let mut out = Vec::new();
    for line in bootconfig.split('\n') {
        let eq = line.find('=');
        let key = line[..eq.unwrap_or(line.len())].trim();
        if key.is_empty() {
            continue;
        }
        let mut value = String::new();
        if let Some(eq) = eq {
            value = line[eq + 1..].trim().to_string();
            if key == "androidboot.boot_device" || key == "androidboot.boot_devices" {
                value.retain(|c| c != '"');
            } else {
                let v = value.strip_prefix('"').unwrap_or(&value);
                let v = v.strip_suffix('"').unwrap_or(v);
                value = v.replace("\", \"", ",");
            }
        }
        out.push((key.to_string(), value));
    }
    out
}

const ANDROIDBOOT_PREFIX: &str = "androidboot.";

/// `ProcessBootconfig` then `ProcessKernelCmdline`: the `ro.boot.*` properties to set, in the
/// order init sets them. `ro.*` is write-once, so what comes first wins (bootconfig beats the
/// command line).
pub fn boot_properties(cmdline: &str, bootconfig: &str) -> Vec<(String, String)> {
    let mut out = Vec::new();
    for (k, v) in parse_bootconfig(bootconfig).into_iter().chain(parse_kernel_cmdline(cmdline)) {
        if let Some(rest) = k.strip_prefix(ANDROIDBOOT_PREFIX) {
            out.push((format!("ro.boot.{rest}"), v));
        }
    }
    out
}

/// `ExportKernelBootProps`: `(source ro.boot.* prop, destination prop, default)`. A default of
/// `None` means "do not set when the source is missing".
pub const EXPORT_MAP: &[(&str, &str, Option<&str>)] = &[
    ("ro.boot.serialno", "ro.serialno", None),
    ("ro.boot.mode", "ro.bootmode", Some("unknown")),
    ("ro.boot.baseband", "ro.baseband", Some("unknown")),
    ("ro.boot.bootloader", "ro.bootloader", Some("unknown")),
    ("ro.boot.hardware", "ro.hardware", Some("unknown")),
    ("ro.boot.revision", "ro.revision", Some("0")),
];

#[cfg(test)]
mod tests {
    use super::*;

    fn kv(v: &[(&str, &str)]) -> Vec<(String, String)> {
        v.iter().map(|(a, b)| (a.to_string(), b.to_string())).collect()
    }

    #[test]
    fn cmdline() {
        assert_eq!(
            parse_kernel_cmdline("console=ttyS0 androidboot.hardware=ranchu androidboot.x=\"a b\" quiet\n"),
            kv(&[("console", "ttyS0"), ("androidboot.hardware", "ranchu"), ("androidboot.x", "a b"), ("quiet", "")])
        );
        assert_eq!(parse_kernel_cmdline("a=\"unbalanced b=c"), kv(&[("a", "unbalanced b=c")]));
        assert_eq!(parse_kernel_cmdline(""), vec![]);
        assert_eq!(parse_kernel_cmdline("k=v=w"), kv(&[("k", "v=w")]));
    }

    #[test]
    fn bootconfig() {
        let bc = "androidboot.serialno = \"abc\"\nandroidboot.x = \"a\", \"b\"\nandroidboot.boot_devices = \"p/1\", \"p/2\"\nflag\nempty =\n";
        assert_eq!(
            parse_bootconfig(bc),
            kv(&[
                ("androidboot.serialno", "abc"),
                ("androidboot.x", "a,b"),
                ("androidboot.boot_devices", "p/1, p/2"),
                ("flag", ""),
                ("empty", ""),
            ])
        );
    }

    #[test]
    fn boot_props_priority() {
        let p = boot_properties("androidboot.hardware=cmd foo=bar", "androidboot.hardware = \"bc\"");
        assert_eq!(p, kv(&[("ro.boot.hardware", "bc"), ("ro.boot.hardware", "cmd")]));
    }
}
