package test;

import test.Big;
import test.Bundle;
import test.Color;
import test.ICallback;
import test.Point;
import test.Rect;
import test.Shape;
import test.Small;
import test.Unmapped;

interface IEverything {
    const int VERSION = 1 << 2;

    void nothing();
    boolean negate(boolean b);
    byte addByte(byte a, byte b);
    char nextChar(char c);
    int addInt(int a, int b);
    long addLong(long a, long b);
    float halfFloat(float f);
    double doubleDouble(double d);

    String echoString(String s);
    @nullable String echoNullableString(@nullable String s);
    CharSequence echoCharSequence(CharSequence cs);
    @nullable CharSequence echoNullableCharSequence(@nullable CharSequence cs);

    byte[] echoBytes(in byte[] b);
    @nullable int[] echoNullableInts(in @nullable int[] v);
    long[] echoLongs(in long[] v);
    boolean[] echoBools(in boolean[] v);
    char[] echoChars(in char[] v);
    float[] echoFloats(in float[] v);
    double[] echoDoubles(in double[] v);
    String[] echoStrings(in String[] v);
    List<String> echoStringList(in List<String> v);
    @nullable List<String> echoNullableStringList(in @nullable List<String> v);
    Map<String, String> echoStringMap(in Map<String, String> m);

    Point echoPoint(in Point p);
    @nullable Point echoNullablePoint(in @nullable Point p);
    Point[] echoPoints(in Point[] p);
    List<Point> echoPointList(in List<Point> p);
    Color echoColor(Color c);
    Small echoSmall(Small s);
    Big echoBig(Big b);
    Color[] echoColors(in Color[] c);
    Small[] echoSmalls(in Small[] s);
    Big[] echoBigs(in Big[] b);
    Map<String, Point> echoPointMap(in Map<String, Point> m);
    Map<String, IBinder> echoBinderMap(in Map<String, IBinder> m);
    void upperAll(inout String[] v);
    void fillPoints(out Point[] p, out List<Point> l);
    Shape echoShape(in Shape s);
    Rect echoRect(in Rect r);
    Bundle echoBundle(in Bundle b);

    IBinder echoBinder(IBinder b);
    @nullable IBinder echoNullableBinder(@nullable IBinder b);
    ICallback echoCallback(ICallback c);
    List<IBinder> echoBinders(in List<IBinder> b);
    IBinder[] echoBinderArray(in IBinder[] b);
    ParcelFileDescriptor echoPfd(in ParcelFileDescriptor f);
    FileDescriptor echoFd(in FileDescriptor f);

    void fillOut(out Point p, out int[] arr, out List<String> l, out Map<String, String> m, int n);
    void doubleInOut(inout Point p, inout int[] arr, inout List<String> l);
    @nullable Point maybeInOut(inout @nullable Point p);
    int sumAll(int a, String s, long l, in int[] v);

    void fail(int kind);
    int failService();
    void callBack(ICallback cb, int code);

    oneway void ping(int x);
    oneway void pingString(String s, in Point p);

    int usesUnmapped(in Unmapped u, int x);
    Unmapped returnsUnmapped();
    void rawList(in List l);
    int afterUnsupported(int x);
    int nullIn(IBinder b, in Point p, in Point q);
    Point nullRet(int kind);
}
