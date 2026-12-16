package test;

oneway interface ICallback {
    void onEvent(int code, String what);
    void onBinder(IBinder b);
}
