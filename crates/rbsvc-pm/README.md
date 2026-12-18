# rbsvc-pm

The binder face of `crates/rbpm`: service `package` (`android.content.pm.IPackageManager`), `IPackageInstaller`, per-session `IPackageInstallerSession` binders,
`IPackageInstallerCallback` registration, observers and status receivers (`IntentSender` -> `IIntentSender.send`), a `rbpm::Host` over small traits (installd client, permission manager, broadcasts, shell prompt),
the boot helpers and the `rbpm-install` CLI. Method tables, threading and deviations: the old `docs/svc/pm.md` (removed from the tree, in git history); wire types: `crates/rbabi-pm`.

```rust
let deps = rbsvc_pm::Deps::new(rbsvc_pm::install::default_config("/data"), "/data/system/rbpm", installd, perms, broadcasts, prompt);
let handles = rbsvc_pm::install(&ps.context_manager(), deps)?;                 // registers `package`
handles.service.boot(&rbsvc_pm::install::boot_partitions("/", "/data"));
```

## Tests (`cargo test -p rbsvc-pm`, 34 incl. the 4 VM ones)

`src` 7 (status extras, conversions), `tests/inproc.rs` 13 (a fake app over `SpIBinder::Local`), `tests/golden.rs` 4 (reply bytes), `tests/coverage.rs` 4 (every code of the three interfaces answered or documented unsupported),
`tests/concurrency.rs` 2, `tests/vm.rs` 4 (real binder device + real `rbinstalld` + real processes; the real `dex2oat64` one is skipped with a message unless run by `tests/real-dex2oat.sh`). Host-only run of the non-VM tests:
`CARGO_TARGET_X86_64_UNKNOWN_LINUX_GNU_RUNNER=env cargo test -p rbsvc-pm --lib --test inproc --test golden --test coverage --test concurrency`.

## Deliberately different

`commit`/`uninstall` are synchronous; the package manager lock is held for a whole install (effects to other services are queued and delivered after it); no verifiers/staged/multi-package/incremental/archiving/key sets/instant apps/moves;
`SessionParams` with a bitmap icon is refused; `package_native` and `launcherapps` are not served. See the old `docs/svc/pm.md` (git history), sections 4 and 10.

## UNVERIFIED

See the old `docs/svc/pm.md` (git history), section 11 (no real framework client has run against it yet).
