// Checks that the macros reject misuse at compile time, with the messages in tests/ui/*.stderr.

#[test]
fn misuse_does_not_compile() {
    trybuild::TestCases::new().compile_fail("tests/ui/*.rs");
}
