package test;

@Backing(type="long")
enum Big {
    ONE = 1,
    HUGE = 0x100000000L,
}
