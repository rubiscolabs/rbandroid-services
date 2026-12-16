//! Parser tests on inline AIDL: every construct of the language as used in frameworks/base and frameworks/native.

use rbaidl::ast::*;
use rbaidl::parser::parse;

fn ok(src: &str) -> Document {
    parse("t.aidl", src).unwrap_or_else(|e| panic!("{e}\n{src}"))
}

fn iface(d: &Document) -> &Interface {
    match &d.types[0].kind {
        Kind::Interface(i) => i,
        k => panic!("{k:?}"),
    }
}

#[test]
fn package_imports_and_interface() {
    let d = ok("package a.b.c;\nimport x.Y;\nimport p.q.R;\ninterface IFoo { void f(); }");
    assert_eq!(d.package, "a.b.c");
    assert_eq!(d.imports, vec!["x.Y", "p.q.R"]);
    assert_eq!(d.types[0].name, "IFoo");
    assert_eq!(iface(&d).methods[0].name, "f");
}

#[test]
fn no_package_and_forward_interface() {
    let d = ok("interface IFoo;");
    assert_eq!(d.package, "");
    assert!(iface(&d).forward);
}

#[test]
fn oneway_at_interface_and_method_level() {
    let d = ok("oneway interface I { void a(); }");
    assert!(iface(&d).oneway);
    let d = ok("interface I { oneway void a(); void b(); }");
    let i = iface(&d);
    assert!(i.methods[0].oneway);
    assert!(!i.methods[1].oneway);
    let d = ok("interface I { @UnsupportedAppUsage oneway void a(); @nullable String b(); }");
    assert!(iface(&d).methods[0].oneway);
    assert_eq!(iface(&d).methods[0].ret.annotations[0].name, "UnsupportedAppUsage");
}

#[test]
fn methods_with_ids_and_directions() {
    let d = ok("interface I { int f(in int a, out String[] b, inout Foo c, long d) = 7; void g() = 0; }");
    let m = &iface(&d).methods[0];
    assert_eq!(m.id, Some(7));
    assert_eq!(m.args.len(), 4);
    assert_eq!(m.args[0].dir, Some(Direction::In));
    assert_eq!(m.args[1].dir, Some(Direction::Out));
    assert_eq!(m.args[1].ty.dims, vec![Dim::Dynamic]);
    assert_eq!(m.args[2].dir, Some(Direction::InOut));
    assert_eq!(m.args[3].dir, None);
    assert_eq!(iface(&d).methods[1].id, Some(0));
}

#[test]
fn constants_and_expressions() {
    let d = ok(r#"interface I {
        const int A = 1;
        const int B = 1 << 3 | 0x10;
        const long C = 0xFFFFFFFFL;
        const String S = "a\"b" + "c";
        const char CH = 'x';
        const boolean T = true && !false;
        const float F = 1.5f;
        const double D = -2.0e3;
        const int N = -(1 + 2) * 3 % 4 - ~5;
        const int REF = A + B;
    }"#);
    assert_eq!(iface(&d).consts.len(), 10);
    assert_eq!(iface(&d).consts[3].value, Expr::Binary("+", Box::new(Expr::Str("a\"b".into())), Box::new(Expr::Str("c".into()))));
    assert_eq!(iface(&d).consts[4].value, Expr::Char('x'));
    assert!(matches!(iface(&d).consts[2].value, Expr::Int { value: 0xFFFF_FFFF, suffix: IntSuffix::Long, hex: true }));
    assert!(matches!(iface(&d).consts[6].value, Expr::Float { single: true, .. }));
}

#[test]
fn operator_precedence() {
    let d = ok("interface I { const int A = 1 + 2 * 3; const int B = 1 | 2 & 3; const int C = 1 << 2 + 1; const int E = 8 >> 1; }");
    let c = &iface(&d).consts;
    let int = |v| Box::new(Expr::Int { value: v, suffix: IntSuffix::None, hex: false });
    assert_eq!(c[0].value, Expr::Binary("+", int(1), Box::new(Expr::Binary("*", int(2), int(3)))));
    assert_eq!(c[1].value, Expr::Binary("|", int(1), Box::new(Expr::Binary("&", int(2), int(3)))));
    // + binds tighter than <<
    assert_eq!(c[2].value, Expr::Binary("<<", int(1), Box::new(Expr::Binary("+", int(2), int(1)))));
    assert_eq!(c[3].value, Expr::Binary(">>", int(8), int(1)));
}

#[test]
fn generics_and_arrays() {
    let d = ok("interface I { void f(in List<String> a, in Map<String, List<Foo>> b, in List<List<int[]>> c, in Foo[3][4] d, in String[] e); }");
    let m = &iface(&d).methods[0];
    assert_eq!(m.args[0].ty.args[0].name, "String");
    assert_eq!(m.args[1].ty.args[1].name, "List");
    assert_eq!(m.args[1].ty.args[1].args[0].name, "Foo");
    assert_eq!(m.args[2].ty.args[0].args[0].dims, vec![Dim::Dynamic], ">> closes two generics");
    assert_eq!(m.args[3].ty.dims.len(), 2);
    assert!(matches!(m.args[3].ty.dims[0], Dim::Fixed(_)));
    assert_eq!(m.args[4].ty.dims, vec![Dim::Dynamic]);
}

#[test]
fn annotations_of_all_kinds_are_parsed() {
    let d = ok(r#"
@VintfStability
@JavaDerive(toString=true, equals=true)
@JavaPassthrough(annotation="@android.annotation.UnsupportedAppUsage(maxTargetSdk = 30, trackingBug = 170729553)")
@Backing(type="int")
@RustDerive(Clone=true, PartialEq=true)
@FixedSize
@Hide
@SensitiveData
@utf8InCpp
@EnforcePermission("android.permission.X")
@RequiresNoPermission
@PermissionManuallyEnforced
@PropagateAllowBlocking
@JavaOnlyStableParcelable
@JavaOnlyImmutable
@Descriptor(value="x.Y")
interface I {
    @EnforcePermission(allOf={"A", "B"}) @nullable(heap=true) @UnsupportedAppUsage(maxTargetSdk=28, publicAlternatives="Use foo()") String f(@utf8InCpp @nullable String a);
    @EnforcePermission(anyOf={"A"}) void g();
    @Unknown(a=1, b="x", c={1,2}) void h();
    @Plain() void i();
}"#);
    let t = &d.types[0];
    assert_eq!(t.annotations.len(), 16);
    assert_eq!(t.annotation("JavaDerive").unwrap().bool_param("toString"), Some(true));
    assert_eq!(t.annotation("Backing").unwrap().str_param("type"), Some("int"));
    assert_eq!(t.annotation("EnforcePermission").unwrap().param("value"), Some(&Expr::Str("android.permission.X".into())));
    assert_eq!(t.annotation("Descriptor").unwrap().str_param("value"), Some("x.Y"));
    let f = &iface(&d).methods[0];
    assert_eq!(f.ret.annotations.len(), 3);
    assert!(f.args[0].ty.is_nullable());
    assert_eq!(f.ret.annotation_names(), vec!["EnforcePermission", "nullable", "UnsupportedAppUsage"]);
    let h = &iface(&d).methods[2];
    assert_eq!(h.ret.annotations[0].params.len(), 3);
    assert!(iface(&d).methods[3].ret.annotations[0].params.is_empty());
}

trait Names {
    fn annotation_names(&self) -> Vec<&str>;
}
impl Names for TypeRef {
    fn annotation_names(&self) -> Vec<&str> {
        self.annotations.iter().map(|a| a.name.as_str()).collect()
    }
}

#[test]
fn forward_declared_parcelables() {
    let d = ok("package p; parcelable Foo; parcelable a.b.Bar; parcelable Baz cpp_header \"x/baz.h\" ndk_header \"y.h\" rust_type \"crate::Baz\"; parcelable Outer.Inner;");
    assert_eq!(d.types.len(), 4);
    let Kind::Parcelable(p) = &d.types[2].kind else { panic!() };
    assert!(!p.structured);
    assert_eq!(p.cpp_header.as_deref(), Some("x/baz.h"));
    assert_eq!(p.ndk_header.as_deref(), Some("y.h"));
    assert_eq!(p.rust_type.as_deref(), Some("crate::Baz"));
    assert_eq!(d.types[3].name, "Outer.Inner");
}

#[test]
fn structured_parcelables_with_defaults() {
    let d = ok(r#"package p; parcelable P {
        int a = 1;
        @nullable String s = "x";
        List<String> l;
        int[] arr = {1, 2, 3};
        long big = 0x7fffffffffffffffL;
        const int K = 3;
        parcelable Nested { int z; }
        enum NE { X, Y }
        E e = E.A;
        ParcelableHolder ext;
        byte b = 3;
        char c = 'a';
        float f = .5;
    }"#);
    let Kind::Parcelable(p) = &d.types[0].kind else { panic!() };
    assert!(p.structured);
    assert_eq!(p.fields.len(), 10);
    assert_eq!(p.consts.len(), 1);
    assert_eq!(d.types[0].nested.len(), 2);
    assert_eq!(p.fields[3].default, Some(Expr::Array(vec![
        Expr::Int { value: 1, suffix: IntSuffix::None, hex: false },
        Expr::Int { value: 2, suffix: IntSuffix::None, hex: false },
        Expr::Int { value: 3, suffix: IntSuffix::None, hex: false },
    ])));
    assert_eq!(p.fields[5].default, Some(Expr::Ref("E.A".into())));
}

#[test]
fn generic_parcelables() {
    let d = ok("parcelable Foo<T, U> { T a; U b; } parcelable Bar<T>;");
    let Kind::Parcelable(p) = &d.types[0].kind else { panic!() };
    assert_eq!(p.type_params, vec!["T", "U"]);
    let Kind::Parcelable(p) = &d.types[1].kind else { panic!() };
    assert_eq!(p.type_params, vec!["T"]);
}

#[test]
fn enums() {
    let d = ok("@Backing(type=\"long\") enum E { A, B = 5, C, D = 1 << 33, }");
    let Kind::Enum { enumerators } = &d.types[0].kind else { panic!() };
    assert_eq!(enumerators.len(), 4);
    assert_eq!(enumerators[0].value, None);
    assert!(enumerators[3].value.is_some());
}

#[test]
fn unions() {
    let d = ok("union U { int a = 5; @nullable String s; List<String> l; U2 u; const int C = 1; }");
    let Kind::Union { fields, consts, .. } = &d.types[0].kind else { panic!() };
    assert_eq!(fields.len(), 4);
    assert_eq!(consts.len(), 1);
}

#[test]
fn nested_types_in_interfaces() {
    let d = ok("interface I { parcelable CallerContext { int a; } enum E { A } union U { int x; } oneway interface Inner { void f(); } void m(in CallerContext c); }");
    let t = &d.types[0];
    assert_eq!(t.nested.len(), 4);
    assert!(matches!(t.nested[3].kind, Kind::Interface(Interface { oneway: true, .. })));
    assert_eq!(iface(&d).methods.len(), 1);
}

#[test]
fn builtin_and_qualified_types() {
    let d = ok("interface I { void f(IBinder a, FileDescriptor b, ParcelFileDescriptor c, CharSequence d, android.os.Bundle e, java.util.List<String> f, ParcelableHolder g, char h, byte i); }");
    let names: Vec<&str> = iface(&d).methods[0].args.iter().map(|a| a.ty.name.as_str()).collect();
    assert_eq!(names[4], "android.os.Bundle");
    assert_eq!(names[5], "java.util.List");
    assert_eq!(names.len(), 9);
}

#[test]
fn keywords_that_are_identifiers_in_some_places() {
    // cpp_header, ndk_header and rust_type are only keywords after a forward parcelable
    ok("interface I { void f(int cpp_header, int ndk_header, int rust_type); }");
    ok("parcelable P { int cpp_header; String rust_type; }");
}

#[test]
fn comments_and_whitespace() {
    let d = ok("/* license */\n// c\npackage p; /** doc */ interface /* x */ I { // end\n  /** m */ void f(/* none */); }");
    assert_eq!(iface(&d).methods.len(), 1);
}

#[test]
fn syntax_errors_have_file_line_col() {
    let e = parse("dir/IFoo.aidl", "package p;\ninterface IFoo {\n  void f(int );\n}").unwrap_err();
    assert_eq!((e.file.as_str(), e.line, e.col), ("dir/IFoo.aidl", 3, 14));
    assert_eq!(e.to_string(), "dir/IFoo.aidl:3:14: expected an identifier, found ')'");
    let e = parse("x.aidl", "interface I { void f() }").unwrap_err();
    assert_eq!((e.line, e.col), (1, 24));
    assert!(e.msg.contains("expected ';'"), "{e}");
    let e = parse("x.aidl", "interface I {").unwrap_err();
    assert!(e.msg.contains("end of file"), "{e}");
    let e = parse("x.aidl", "interface I { void f(); } #").unwrap_err();
    assert!(e.msg.contains("unrecognized character"), "{e}");
    let e = parse("x.aidl", "package p; wat I {}").unwrap_err();
    assert!(e.msg.contains("expected 'parcelable'"), "{e}");
    let e = parse("x.aidl", "@Foo(a=1, a=2) interface I {}").unwrap_err();
    assert!(e.msg.contains("redefine parameter a"), "{e}");
    let e = parse("x.aidl", "interface I { void f() = 99999999999; }").unwrap_err();
    assert!(e.msg.contains("method id") || e.msg.contains("int value"), "{e}");
    let e = parse("x.aidl", "interface I { void f(List<@a String> x); }").unwrap_err();
    assert!(e.msg.contains("type arguments"), "{e}");
}

#[test]
fn multiple_types_in_one_file() {
    let d = ok("package p; parcelable A; parcelable B { int x; } enum C { X } interface D {}");
    assert_eq!(d.types.len(), 4);
}

#[test]
fn deeply_nested_generics_close_with_adjacent_gts() {
    ok("interface I { void f(in Map<String, Map<String, List<String>>> x); }");
}

#[test]
fn unicode_in_comments_and_strings() {
    let d = ok("interface I { /* héllo 世界 */ const String S = \"é\"; }");
    assert_eq!(iface(&d).consts[0].value, Expr::Str("é".into()));
}
