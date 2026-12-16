package test;

import test.Color;

/** A structured parcelable with defaults for every kind of field. */
@JavaDerive(toString=true, equals=true)
parcelable Point {
    const int ORIGIN = 0;
    const String KIND = "point";

    int x = 5;
    int y;
    String label = "pt";
    @nullable String note;
    Color color = Color.GREEN;
    int[] vals = {1, 2};
    long big = 0x7fffffff0L;
    float f = 1.5f;
    boolean flag = true;
    byte b = 3;
    char c = 'a';
    List<String> tags;
    double d = -2.25;
}
