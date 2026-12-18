# rbabi-pm

Hand written, bit-exact wire types of the package manager parcelables of Android 16 QPR2: `PackageInfo`, `ResolveInfo`, `SigningInfo`/`SigningDetails`/`Signature`,
`InstallSourceInfo`, `PackageInstaller.SessionParams`/`SessionInfo`, `PermissionInfo`/`PermissionGroupInfo`, `ChangedPackages`, `ModuleInfo`, `InstantAppInfo`, `PackageManager.Property`/`ComponentEnabledSetting`,
`KeySet`, `PackageStats`, `StorageStats`, `LauncherActivityInfoInternal`, `IncrementalStatesInfo`, `SuspendDialogInfo`, `VerifierDeviceIdentity`, `Attribution`, `FeatureGroupInfo`, plus the typed-object
`ParceledListSlice` helpers. The component infos, `FeatureInfo`, `VersionedPackage` and `IntentFilter` come from `rbabi-app` / `rbabi-intent`.

Spec, with the Java file and line of every layout: the old `docs/abi/android16/pm.md` (removed from the tree, in git history). Service using it: `crates/rbsvc-pm`.

## Tests (27, `cargo test -p rbabi-pm`)

14 golden byte vectors hand derived from the Java `writeToParcel` (empty and small `PackageInfo`, `ResolveInfo`, `PermissionInfo`, `SessionParams` (38 words), `InstallSourceInfo`, `SigningDetails` (unknown / single signer),
`Signature`, `ChangedPackages`, `Property`, `ComponentEnabledSetting`, an inline `ParceledListSlice`), round trips of every type with all fields set, the `ApplicationInfo` squash marker arithmetic, a slice completed through its retriever binder,
a 200-package slice crossing 64 KiB, the permission map in `ArrayMap` order, refusal of `Bitmap` icons.

## Deliberately different

* `SigningDetails.mPublicKeys` is written as a null set (read back opaquely when Java wrote one). `Bitmap` / `DataLoaderParamsParcel` fields are written as null and refused on read.
* Components of a `PackageInfo` share one `ApplicationInfo` by *value* (Java: by identity). Same bytes for a reader.
* Arrays of strings never carry null elements (a null reads as `""`).

## UNVERIFIED

See section 8 of the old `docs/abi/android16/pm.md` in git history (no capture of a real Java peer; `PermissionInfo.validPurposes`; `ArrayMap` order of the permission map).
