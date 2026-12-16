# Android 16 QPR2 wire layouts: Bundle, Uri, Intent, IntentFilter and friends

Crate: `crates/rbabi-intent`. Spec = the hand-written Java in `android/src/frameworks_base`
(`core/java/android/{os,content,net,app}/...`), branch `android16-qpr2-release`. Every layout below was read
from that source (file:line given); the crate has golden-byte tests derived from it. Paths are relative to
`frameworks_base/core/java/android/` unless stated.

Conventions (Parcel.java): `int32` little endian, everything 4-byte aligned. `String16` = `writeString`
(= `writeString16`, int32 length in UTF-16 units, -1 null, units, NUL, pad). `String8` = `writeString8`
(int32 **byte** length, -1 null, bytes, NUL, pad; Java writes JNI *modified* UTF-8: NUL = `C0 80`,
supplementary chars as two 3-byte surrogates, `core/jni/android_os_Parcel.cpp:288`). `boolean` = int32 0/1.
`writeTypedObject` = int32 1 + data, or int32 0. `writeParcelable` = String16 class name, then the data
(`os/Parcel.java:2875`; a null is a null class name).

## 1. `Parcel.writeValue` / `readValue` (os/Parcel.java)

`int32 type`, then the body. Types with a **length prefix** (`isLengthPrefixed`, :5153): MAP, PARCELABLE, LIST,
SPARSEARRAY, PARCELABLEARRAY, OBJECTARRAY, SERIALIZABLE: `int32 type, int32 byteLength, body`; the reader checks
the body used exactly `byteLength` (:4740-4754; mismatch = `BadParcelableException`, we reject it).

| tag | VAL_ | body (`writeValue(int, Object)` :2762, read :4987) |
|---|---|---|
| -1 | NULL | nothing |
| 0 | STRING | String16 |
| 1 | INTEGER | int32 |
| 2 | MAP* | int32 N (-1 null), N x (writeValue key, writeValue value) (:1463) |
| 3 | BUNDLE | Bundle blob (section 2); not length prefixed |
| 4 | PARCELABLE* | String16 class name + `writeToParcel` data |
| 5 | SHORT | int32 |
| 6 | LONG | int64 |
| 7 | FLOAT | float32 |
| 8 | DOUBLE | float64 |
| 9 | BOOLEAN | int32, read as `== 1` (:5032) |
| 10 | CHARSEQUENCE | `TextUtils.writeToParcel` (section 3) |
| 11 | LIST* | int32 N, N x writeValue (:1613) |
| 12 | SPARSEARRAY* | int32 N, N x (int32 key, writeValue) (:1652) |
| 13 | BYTEARRAY | int32 N + bytes padded |
| 14 | STRINGARRAY | int32 N, N x String16 (nullable) |
| 15 | IBINDER | strong binder |
| 16 | PARCELABLEARRAY* | int32 N, N x writeParcelable (class name + data, **no per element length**) (:4708) |
| 17 | OBJECTARRAY* | int32 N, N x writeValue (:1632) |
| 18 | INTARRAY | int32 N, N x int32 |
| 19 | LONGARRAY | int32 N, N x int64 |
| 20 | BYTE | int32 |
| 21 | SERIALIZABLE* | String16 class name, byte[] (ObjectOutputStream bytes) (:3078) |
| 22 | SPARSEBOOLEANARRAY | int32 N, N x (int32 key, int32 byte-as-int); readable only, `writeValue` has no case for it |
| 23 | BOOLEANARRAY | int32 N, N x int32 |
| 24 | CHARSEQUENCEARRAY | int32 N, N x TextUtils form |
| 25 | PERSISTABLEBUNDLE | Bundle blob |
| 26 | SIZE | int32 w, int32 h |
| 27 | SIZEF | float w, float h |
| 28 | DOUBLEARRAY | int32 N, N x float64 |
| 29 | CHAR | int32 |
| 30 | SHORTARRAY | int32 N, N x int32 |
| 31 | CHARARRAY | int32 N, N x int32 |
| 32 | FLOATARRAY | int32 N, N x float32 |

`*` = length prefixed. `getValueType` order (:2671) decides the tag a Java value gets; irrelevant to the
reader. A null `String`, array, `Bundle` or `List` is written as `VAL_NULL`; a `VAL_STRING`/array with a -1
length still reads as null (we map both to `Value::Null`).

**Correction to the brief:** a `VAL_PARCELABLE` is length prefixed, so *any* Parcelable can be carried raw
without a registry (`ParcelableValue { class_name, payload: Bytes }`). The registry (`ClassRegistry`) is needed
only for `VAL_PARCELABLEARRAY` elements, which have no length of their own: each element class needs a skipper;
an unknown class is an error naming the class.

Rust: `value::{Value, ParcelableValue, Payload, NamedParcelable, BinderRef}`, `registry::ClassRegistry`.

## 2. Bundle / BaseBundle / PersistableBundle (os/BaseBundle.java)

`BaseBundle.writeToParcelInner` (:1853-1902) and `readFromParcelInner` (:1904-1960):

```
empty (no entries, or EMPTY_PARCEL):  int32 0                            (no magic, no trailing boolean)
otherwise:  int32 length             bytes of the body below; magic excluded; multiple of 4
            int32 magic              0x4C444E42 "BNDL" (:61) or 0x4C444E44 "BNDN" (:62, native writers)
            body = writeArrayMapInternal (Parcel.java:1488):
                   int32 N, N x { String16 key, writeValue(value) }       keys in ArrayMap order
            int32 mHasIntent         writeBoolean (:1872, :1896)   <- new in Android 16
null (Parcel.writeBundle(null), Parcel.java:1568):   int32 -1
```

* `ArrayMap` order is ascending `String.hashCode()` of the key, equal hashes in insertion order. We write that
  order; the reader accepts any (it `append`s and falls back to `put`, ArrayMap.java:643) but rejects duplicate
  keys (`validate`, ArrayMap.java:673; also what we do).
* `mHasIntent` ("the bundle definitely contains an Intent value") is set by `Bundle.putParcelable` of an
  `Intent` (Bundle.java:604) and merged by `putAll` (:411). Only `hasIntent` bundles write 1.
* `Bundle.writeToParcel` (Bundle.java:1554) and `PersistableBundle.writeToParcel` (PersistableBundle.java:361)
  differ only in the allowed-fds flag; wire identical. PersistableBundle values are restricted (`isValidType`,
  PersistableBundle.java:68) and a nested one is `VAL_PERSISTABLEBUNDLE`.
* A lazily unparcelled Java bundle re-writes its blob verbatim (`appendFrom`, BaseBundle.java:1871), so typed and
  raw forms write the same bytes.

Rust (`bundle`): `Bundle` is either typed (`BundleMap` of `Value`) or a lossless raw wire blob
(`Bundle::from_wire`, `raw_wire`, `is_raw`); a bundle read from a parcel is raw (header-checked only) and
decoded on first access (`map()`) or modification (`map_mut()`, any `put_*`). `to_wire` / `write_to_parcel` write the
same bytes for both. Public API for other crates: `Bundle::{new, from_map, from_wire, put*, get*, map, map_mut,
keys, remove, put_all, has_intent, to_wire, write_nullable, read_nullable}`, `put_parcelable::<T:
NamedParcelable>` / `get_parcelable_as::<T>`, typed getters with Java's null semantics. `PersistableBundle` wraps
a `Bundle` (read access through `Deref`, restricted `put`).

Binder / fd values: a typed bundle writes `Value::IBinder` straight into the parcel (registered object). A
*raw* blob must not contain binder objects (their offsets live in the parcel's side table): `from_wire` refuses
bytes that look like they hold some, and `Bundle::read_nullable` decodes such a bundle in place instead.

## 3. TextUtils.writeToParcel (text/TextUtils.java:804, :864)

Plain string (`!(cs instanceof Spanned)`): `int32 1, String8`. A null `CharSequence` writes `1, -1`. A
`Spanned`: `int32 0, String8, (int32 spanTypeId, span data, 3 x int32 where)*, int32 0`. Reader:
`int32 kind, String8`; null string -> null; kind 1 -> plain. **Styled text is not supported**: each span class has
its own un-prefixed data, so skipping needs all of them; `read_char_sequence` returns an error (`BAD_TYPE`).

## 4. Uri (net/Uri.java)

`Uri.CREATOR` (:1820), `Uri.writeToParcel(Parcel, Uri)` (:1846):

```
null              int32 0
StringUri         int32 1, String8(uriString)               (:498, :519)
OpaqueUri         int32 2, String8(toString())              (:873, :898)
HierarchicalUri   int32 3, String8(toString())              (:1187, :1224)
```

The reader re-parses the string (`OpaqueUri.readFrom` :887, `HierarchicalUri.readFrom` :1206); an unknown type id
throws. As a Parcelable value the class name is `android.net.Uri$StringUri` / `$OpaqueUri` / `$HierarchicalUri`.
`Part` (encoded/decoded, `Part.NULL` vs `Part.EMPTY`, `isEmpty` true for both) and `PathPart` (encodes keeping
`/`, `makeAbsolute`, segments) follow Uri.java:2046-2339; `Uri::{parse, from_parts, from_file, build_upon,
encode, decode, to_string, ...}`; `equals`/`hashCode`/`compareTo` are by `toString()`.

## 5. ComponentName (content/ComponentName.java)

`writeToParcel(out, flags)` (:346): `String16 package, String16 class`. Static `writeToParcel(c, out)` (:362): a
null component is a **single** `int32 -1`. `readFromParcel(in)` (:381): reads the package, null -> null, else the
class. `CREATOR` (:386) requires both non-null.

## 6. Intent (content/Intent.java)

`writeToParcel` (:12786-12857), `readFromParcel` (:12877-12933):

```
String8 action            Uri (Uri.writeToParcel static)    String8 type    String8 identifier
int32 flags               int32 mExtendedFlags              String8 package ComponentName (nullable form)
int32 1 + Rect(4 x int32) | int32 0                         sourceBounds
int32 N, N x String8      categories, ArraySet order (hash order); 0 when none
int32 1 + Intent | 0      selector                          int32 1 + ClipData | 0      clipData
int32 mContentUserHint    (default UserHandle.USER_CURRENT = -2)
Bundle (writeBundle: blob or -1)   extras
int32 1 + Intent | 0      mOriginalIntent
if Flags.preventIntentRedirect():                                    (see UNVERIFIED 1)
    int32 0 | int32 1, strong binder (creator token, may be null),
                       int32 N, N x { int32 type, String8 key, int32 index }   (NestedIntentKey, ArraySet order)
```

`mLocalFlags`, `mLaunchToken` never travel. Constants: `consts.rs` is generated from Intent.java (all
`FLAG_*`, `EXTENDED_FLAG_*`, `URI_*`, `FILL_IN_*`, 443 `ACTION_*/CATEGORY_*/EXTRA_*` strings with plain literal values).

### ClipData / ClipDescription (content/ClipData.java:1366-1410, ClipDescription.java:585-618)

```
ClipDescription: TextUtils(label) | writeStringList(mimeTypes) | writePersistableBundle(extras) |
                 int64 timestamp | boolean isStyledText | int32 classificationStatus |
                 writeBundle(Bundle of "entity type" -> float)
ClipData:        ClipDescription | int32 0 (no icon) or 1 + Bitmap | int32 N |
                 N x { TextUtils(text), String8 htmlText, typed Intent, typed IntentSender,
                       typed Uri, typed ActivityInfo (only if mParcelItemActivityInfos), typed TextLinks }
```

Icon `Bitmap`, `ActivityInfo` and `TextLinks` have no length prefix and are not decodable here: read as
non-null -> error; written as null.

## 7. IntentFilter (content/IntentFilter.java:2952-3033, :3084-3146)

```
String16[] mActions (writeStringArray, ArraySet order)
5 x { int32 1 + writeStringList | int32 0 }   categories, dataSchemes, staticDataTypes, dataTypes, mimeGroups
int32 N, N x PatternMatcher      scheme specific parts
int32 N, N x AuthorityEntry      { String16 origHost, String16 host, int32 wild, int32 port }   (:1195)
int32 N, N x PatternMatcher      paths
int32 priority, hasStaticPartialTypes, hasDynamicPartialTypes, autoVerify, instantAppVisibility, order
int32 1 + PersistableBundle | 0  mExtras
int32 N, N x UriRelativeFilterGroup   { int32 action, int32 n, n x { int32 part, int32 patternType, String16 filter } }
```

`PatternMatcher` (os/PatternMatcher.java:191-201): `String16 pattern, int32 type, int32[] parsedPattern` (-1 for
none; only `PATTERN_ADVANCED_GLOB` has one). Only the auto-verify bit of `mVerifyState` travels.

Matching is ported 1:1: `matchAction` (:872), `matchData` (:1742), `matchDataAuthority` (:1680),
`matchCategories` (:1904), `matchExtras` (:1941), `match` (:2452), `findMimeType` (:3150), `AuthorityEntry.match` (:1263),
`PatternMatcher.matchPattern` (:214) / `matchGlobPattern` (:230) / `parseAndVerifyAdvancedPattern` (:315) /
`matchAdvancedPattern` (:481), `UriRelativeFilterGroup.matchGroupsToUri` (:91). `IntentFilter::match_intent(&Intent)` matches an intent by its own
type (no `ContentResolver` type resolution). Constants `MATCH_CATEGORY_*`, `NO_MATCH_*` as in the source.

`ResolveInfo` (references `ActivityInfo`/`ServiceInfo`/...) is **not** implemented here: it belongs with the
package-info crate.

## 8. Small shared parcelables

* `UserHandle` (os/UserHandle.java:631): one int32. Static form (:644): null = `USER_NULL` (-10000).
* `ParcelUuid` (os/ParcelUuid.java:133): int64 most, int64 least. (`java.util.UUID` itself is Serializable.)
* `Messenger` (os/Messenger.java:96), `ResultReceiver` (os/ResultReceiver.java:114), `RemoteCallback`
  (os/RemoteCallback.java:99), `IntentSender` (content/IntentSender.java:423), `PendingIntent`
  (app/PendingIntent.java:1493): one strong binder. `CREATOR` yields a null *object* for a null binder for
  Messenger/IntentSender/PendingIntent (:1502); `ResultReceiver`/`RemoteCallback` wrap whatever they read.
  `PendingIntent.writePendingIntentOrNullToParcel` (:1523) = the binder (or null) then in-process
  `OnMarshaledListener`s (none by default, not modelled).
* `ParceledListSlice<T>` / `StringParceledListSlice` (content/pm/BaseParceledListSlice.java:72, :172):
  `int32 N; if N > 0: class name String16 (not for the String variant); (int32 1, element)*; if cut short:
  int32 0 + retriever binder`. We write everything inline (Java readers accept it) or chunked with our own
  `SliceRetriever` binder; the reader follows a retriever with `transact(FIRST_CALL_TRANSACTION, int32 i)`
  (reply: no-exception header, then `(int32 1, element)*`, a final 0 if more remain).
* `SparseArray` (Parcel.java:1652), `SparseBooleanArray` (:1667), `SparseIntArray` (:1685), `ArrayMap`
  (:1488), typed array map (:1534): helpers in `small`.
* `Rect` is `rbabi_base::Rect` (Rect.java:763: 4 x int32), class name `android.graphics.Rect`.

## UNVERIFIED / limitations

1. `Flags.preventIntentRedirect()` (Intent creator-token section): an aconfig flag, release value not in the
   source. `Intent.removeLaunchSecurityProtection` (a `@FlaggedApi(FLAG_PREVENT_INTENT_REDIRECT)` method) *is*
   in `~/Android/Sdk/platforms/android-36.1/android.jar`, so the flag is on in the release SDK; assumed on for the
   emulator image too. `intent::set_prevent_intent_redirect(false)` turns the section off. A wrong value desyncs
   every Intent after the original-intent field.
2. `Flags.relativeReferenceIntentFilters()` (trailing `UriRelativeFilterGroup`s of `IntentFilter`): `UriRelativeFilterGroup`
   is in the public jars of API 36 and 36.1: assumed on (writer always writes the count; reader reads groups).
3. `Uri.decode` of a malformed `%` escape (libcore `UriCodec`, not in the checkout): decoded to U+FFFD per bad
   escape; the exact Java replacement behaviour was written from memory.
4. Strings with lone UTF-16 surrogates are not representable (`rbbinder::read_string16` and Rust `String` are
   lossy): they come back as U+FFFD.
5. `RectF`, `Point`, `PointF` layouts (registry skippers) are from `rbabi_base`; only `Rect` was re-read in the
   source (`graphics/java/android/graphics/Rect.java`, fetched singly, not in the checkout).
6. Class names for `Rect*`/`Point*` (`android.graphics.*`) and the other registry entries are
   `Class.getName()` by convention, not looked up in a classloader.
7. `rbbinder` gaps that make binder-carrying values (any `IBinder`, `PendingIntent`, `IntentSender`,
   `Messenger`, creator tokens, ParceledListSlice retriever) not bit-exact today: (a) libbinder writes/reads an
   extra int32 *stability* word after every flat binder object (`Parcel.cpp:224-243`
   `finishFlattenBinder/finishUnflattenBinder`), `rbbinder::Parcel::{write,read}_strong_binder` do not; (b) the
   raw copy of a parcel region that contains binder/fd objects needs `Parcel::append_from(&src, start, len)`
   (Parcel.java `appendFrom`), which copies the data *and* the objects table entries (dup'ing fds): this crate
   works around it with a byte scan (`BINDER_TYPE_*` tags; a null binder with zero binder/cookie is plain data) and
   refuses / decodes-in-place instead of corrupting. `Parcel::binder_object_offsets()` (parcel_edit) would make
   the scan exact.
8. Parcelables that hold binder/fd objects and are not registered single-binder classes cannot be carried as
   raw bytes: reading one from a bundle is an error naming the class (`BAD_TYPE`).
9. `ClipData` icon (`Bitmap`), item `ActivityInfo` and `TextLinks`, styled `CharSequence`s: errors on read, null
   on write.
10. `HashMap` iteration order of `VAL_MAP` is not reproduced (we keep the order given); a Java reader does not
    depend on it.
11. `PendingIntent.OnMarshaledListener` hooks and `Parcel` read-write helpers (`hasReadWriteHelper`, which makes
    Java unparcel eagerly but writes the same bytes) are in-process features and not modelled.
12. `Intent.mCreatorTokenInfo.nested_intent_keys` order is ArraySet hash order (`Objects.hash(type, key, index)`);
    a Java-written order is preserved on read.
