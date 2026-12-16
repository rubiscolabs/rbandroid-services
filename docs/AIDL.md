# AIDL: parser and Rust generator (`rbaidl`, `rbifaces`)

The services that replace `system_server` speak to real Android apps, so every interface in `.aidl` form must be
usable from Rust with **exactly the wire format the Java backend of the AIDL compiler produces and consumes** in Android 16
QPR2 (the framework side of every call is Java). `rbaidl` is a parser and generator for that; `rbifaces` holds its output.

```
crates/rbaidl      lexer, parser, type resolution, constant evaluator, code generator, `rbaidlc` CLI, `rbaidl::rt` runtime helpers
crates/rbifaces    generated interfaces (src/gen/**, committed), map.cfg (type mapping), targets.txt (what to generate)
tools/gen-aidl.sh  regenerates / checks / reports
```

## What is generated

For every selected interface `android.os.IFoo` a module `crate::gen::android::os::i_foo`:

| item | meaning |
|---|---|
| `DESCRIPTOR` | `"android.os.IFoo"` (or `@Descriptor`) |
| `transactions::GET_BAR` | `FIRST_CALL_TRANSACTION + id`; ids in declaration order unless `= N` is given |
| `METHODS: &[rt::MethodInfo{name, code, oneway, supported}]`, `method_name(code)` | every declared method, supported or not |
| `trait IFoo: Send + Sync + 'static` | one method per supported AIDL method (snake case), default body `Err(Status::unsupported("IFoo.bar"))`, returns `rbbinder::Result<T>` |
| `FooStub<T: IFoo>` | `rbbinder::Remotable`: server side. `new`, `inner`, `into_binder` |
| `FooProxy` | implements `IFoo` over an `SpIBinder`: client side (our server calling an app: `IApplicationThread`, `IWindow`...). `new`, `binder`, `From<SpIBinder>` |
| constants | `const int X = 1 << 3;` becomes `pub const X: i32 = 8;` (strings `&str`, arrays `&[T]`) |
| nested types | structured parcelables, unions and enums declared inside, in the same module (`Outer_Inner` when nested twice) |

Structured parcelables, unions and enums that a selected interface needs (transitively) are generated in their own
modules (`crate::gen::android::gui::display_info::DisplayInfo`); the path of a type does not depend on what else is selected.

### Rust types

| AIDL | in a parameter | owned (return, `out`, field) |
|---|---|---|
| `boolean byte char int long float double` | `bool i8 u16 i32 i64 f32 f64` | same |
| `String`, `CharSequence` | `&str` | `String` |
| `byte[]` / `int[]` / `long[]` / `T[]` / `List<T>` | `&[u8]` / `&[i32]` / `&[i64]` / `&[T]` | `Vec<u8>` / `Vec<i32>`... |
| `Map<String, T>` | `&BTreeMap<String, T>` | `BTreeMap<String, T>` |
| `IBinder`, any interface | `&SpIBinder` (build a typed proxy with `FooProxy::new(binder.clone())`) | `SpIBinder` |
| `ParcelFileDescriptor`, `FileDescriptor` | `&OwnedFd` | `OwnedFd` |
| enum | the generated newtype `Foo(pub i32)` (unknown values survive), `Copy` | same |
| structured parcelable / union | `&Foo` | `Foo` (`Default` = the AIDL defaults) |
| mapped Java parcelable | `&RustType` | `RustType` |
| `@nullable T` | `Option<...>` of the above | `Option<T>` |
| `out` / `inout` | `&mut Owned` (an `inout @nullable` parcelable is `&mut Option<T>`) | |

Interfaces are plain binders on purpose: the generated code never depends on interfaces you did not ask for.

### Wire rules implemented (all from `generate_java_binder.cpp`, `aidl_to_java.cpp`, `generate_java.cpp`, `Parcel.java`)

* Request: `writeInterfaceToken` (policy word, work source `-1`, `'SYST'`, String16 descriptor), then every `in`/`inout` argument.
  An `out` array sends only its length (the stub allocates it; more than 1,000,000 is refused); other `out` arguments send nothing.
* Reply: `writeNoException` (int 0), the return value, then every `out`/`inout` argument. Exceptions: code, String16 message,
  int 0 (no remote stack trace), service specific code. `oneway`: no reply, `FLAG_ONEWAY`. A reply header of `EX_HAS_REPLY_HEADER` is skipped.
* The stub enforces the token for codes in `FIRST_CALL_TRANSACTION..=LAST_CALL_TRANSACTION`; a request for another interface gets
  `SecurityException("Binder invocation to an incorrect interface")`; an unknown code is `UNKNOWN_TRANSACTION`.
* Primitives: `boolean/byte/char/int` are int32, `long` int64, floats IEEE. `String`: String16, `-1` = null. `CharSequence`:
  typed-object marker, kind `1`, `writeString8` (styled text is refused).
* Arrays and lists: int32 count (`-1` null) then elements; `byte[]` is raw bytes padded to 4; enums are their backing type
  (`byte` by default; an array of a byte-backed enum is a `byte[]`); `List<IFoo>`/`IBinder[]` are binder objects.
* Parcelables (also unions): **typed object**, an int32 `1` then the data (or `0` for null), whether `@nullable` or not.
  Structured parcelable data: int32 size counted from the size word, fields in order; readers stop at the size (unknown trailing
  fields are skipped, missing ones keep their defaults). Union: int32 tag (index of the field), then the value.
  A forward-declared (`parcelable Foo;`) parcelable's data is whatever its Java `writeToParcel` writes: it needs a mapping.
* `Map<String, T>`: int32 count (`-1` null), then per entry String16 key and the value.
* Binders: `Parcel::write_strong_binder` (flat object plus the stability word, in rbbinder). `ParcelFileDescriptor`: marker, int32 comm flag, fd.

### Nulls

Opt-in per method (`map.cfg`), for the nulls Java clients really send:

```
nullable_in = IActivityManager.broadcastIntent*:caller,resultTo,map,options   # Interface.method:arg,arg (`*` suffix on the method, `*` as the arg = all)
nullable_return = INotificationManager.getNotificationChannel*                # the result may be null
```
A listed in-argument becomes `Option<&T>` (in the trait, the stub and the proxy) and a null on the wire is passed as `None` instead of
a `NullPointerException` reply; a listed result becomes `Option<T>`. The interface may be given as a simple or a qualified name. **Listing a
method changes its trait signature**, so only list methods that no implementer of the trait defines yet (or change the implementer in the
same commit): a signature mismatch is a compile error (`E0053`) in the adapter. Methods the adapters hand-decode are listed in map.cfg
as `#DISABLED# ...` lines when an adapter implements them through the trait.

A Java peer may send `null` where the AIDL says nothing about it. Policy `null_policy` (map.cfg):
* `lenient` (default): a null `String`, array, `List` or `Map` that is not `@nullable` reads as empty. A null parcelable or
  binder where none is allowed makes the call reply `NullPointerException`. Fields of parcelables are always read leniently.
* `strict`: every such null is a `NullPointerException` reply.

## Methods that cannot be generated

If a method uses a type that cannot be marshalled it is **unsupported**: absent from the trait and the proxy, and the stub answers
`UnsupportedOperationException("IFoo.bar")` **without reading the arguments** (the callee may leave the parcel unread). The transaction
numbers of all other methods are unaffected. Causes (also the names in `--report`):

* an unmapped Java parcelable (`parcelable Intent;`): the type's qualified name
* an unmapped generic parcelable: `<generic Name>`; raw `List` / `Map` (Java `writeValue` encoding): `<raw List>`, `<raw Map>`
* `ParcelableHolder`, fixed-size or multi-dimensional arrays, `List<int>`-like generics, maps with non-String keys
* an `out`/`inout` parcelable whose mapped Rust type has no `Default`: `<out/inout without Default: Type>`
* a structured parcelable with a blocked field blocks the methods that use it, reported as the leaf type

## Mapping Java parcelables: `crates/rbifaces/map.cfg`

```
crate_path = crate::r#gen            # how generated code names its own tree (edition 2024: `gen` is reserved)
derive = Debug                       # derives for generated structs/unions (Clone is dropped when a field holds an fd, PartialEq when a binder)
null_policy = lenient
android.graphics.Rect = rbabi_base::Rect     # qualified AIDL name = Rust path implementing rbbinder::Parcelable
default android.graphics.Rect                # this Rust type implements Default
opaque android.os.Bundle                     # carried as raw bytes: rbaidl::rt::Bundle (binders/fds inside are lost)
binder android.app.IFoo                      # an interface without an .aidl file: marshalled as an IBinder
skip android.app.IBar                        # generate nothing for this interface
skip android.app.IBar.method                 # make this method unsupported
```

To add a mapping: write the Rust type (it must implement `rbbinder::Parcelable` for **exactly** the bytes after the typed-object
marker: what Java's `writeToParcel` writes, no size prefix), add the `Name = path` line, add `default Name` if it implements
`Default` (needed for `out` parameters; without it fields of that type are `Option<T>`), run `tools/gen-aidl.sh`, then
`cargo build -p rbifaces`. A mapped type is used whatever the type arguments of the AIDL type are. Names are the qualified AIDL
names (`android.view.WindowManager.LayoutParams`; nested types are dotted); the report prints the exact spelling to use.

Mapped types must not depend on generated code in a cycle (they can be used by generated code, not the other way round).
A mapping wins over a generated definition of the same name.

## Regenerating (atomic)

`tools/gen-aidl.sh` writes into `crates/rbifaces/.gen-staging`, checks that the result compiles (a copy of rbifaces outside the workspace,
`target/gen-check`, with its own target directory), and only then swaps `src/gen` with the staging directory in one
`renameat2(RENAME_EXCHANGE)`: a concurrent `cargo build` sees the old or the new tree, never a mix. When the generated code does not compile
the script stops with the compiler errors and leaves `src/gen` as it was. Mapping a type or listing a `nullable_*` method changes the Rust
signatures of trait methods (previously unsupported methods appear; listed ones change): check the dependents (`cargo test --no-run -p rbsvc-*`).

## Using it

```
tools/gen-aidl.sh            # regenerate crates/rbifaces/src/gen
tools/gen-aidl.sh --check    # fail if it is stale
tools/gen-aidl.sh --report   # unmapped types by number of methods blocked
rbaidlc --root DIR... --config map.cfg --out DIR [--only NAME...] [--only-file F] [--check] [--crate-path P] [--rt-path P]
rbaidlc --root DIR... --config map.cfg --report [--only NAME...] [--top N]
```

`--only` takes qualified names, `pkg.*` (interfaces of a package) or `pkg.**` (and sub-packages). Roots are the directories package
paths start at; the first declaration of a name wins; roots may overlap. `--out` removes stale generated files (only those with the
`@generated` header). Output is deterministic. Add an interface by adding its name to `crates/rbifaces/targets.txt`; a name missing
from the checkout is skipped with a note.

Report format (tab separated): a summary line (`245 interfaces, 3700 methods, 2896 supported (78.3%), 804 blocked`), then
`blocking type<TAB>methods blocked`, most blocking first, ties by name (a method counts once per distinct blocking type), then per
interface `name<TAB>methods<TAB>supported`.

A server implements the trait and registers the stub:

```rust
struct Impl;
impl IServiceCallback for Impl { fn on_registration(&self, name: &str, binder: &SpIBinder) -> rbbinder::Result<()> { Ok(()) } }
let binder = ServiceCallbackStub::new(Impl).into_binder();
// calling back an app:
let app = ApplicationThreadProxy::new(binder_from_the_app);
```

## Tests (`cargo test -p rbaidl -p rbifaces`; the repository's cargo runner is a VM, use `CARGO_TARGET_X86_64_UNKNOWN_LINUX_GNU_RUNNER=env` to run on the host)

* `tests/parse.rs`: every construct on inline AIDL, errors with `file:line:col`.
* `tests/corpus.rs`: parses every `.aidl` of frameworks/base, frameworks/native, system/core in the checkout (1741 files, 0 failures).
* `tests/wire.rs`: generated stub wired to generated proxy (types, nullable, out/inout, oneway, exceptions, bad token, unknown code, versions of structured parcelables).
* `tests/golden.rs`: exact bytes a Java backend writes/reads, derivation in the comments. `tests/codegen.rs`: selection, closure, blockers, report, determinism, whole checkout.
* `tests/gen` is generated from `tests/aidl` with `rbaidlc --root crates/rbaidl/tests/aidl --config crates/rbaidl/tests/test.cfg --out crates/rbaidl/tests/gen --only 'test.*' test.Empty` and checked for staleness.

## Known gaps

* Raw `List` and `Map` (Java `writeValue`/`readValue` encoding), `ParcelableHolder`, fixed-size arrays, generic parcelables other than through a mapping.
* Styled `CharSequence`; Bundle contents are opaque (`rt::Bundle`) unless a richer type is mapped.
* `rbbinder::Status::read_header` does not handle `EX_HAS_NOTED_APPOPS_REPLY_HEADER` (-127), which Java servers prefix to replies after app-ops were noted.
* Trailing data after the arguments is ignored (the Java stub's `enforceNoDataAvail` is not applied).
* Transaction codes follow the AIDL rules and were not cross-checked against the dex of the Android 16 framework.
* Interface-typed parameters are `SpIBinder`, not typed objects; there is no `asInterface` that returns the local implementation.
