// A traced enum's variants hold no fields.
// expect: a traced enum's variants hold no fields
use eventtrace_rs::Enum;

#[derive(Enum)]
enum Cause {
    Hazard,
    Miss(u8),
}

fn main() {}
