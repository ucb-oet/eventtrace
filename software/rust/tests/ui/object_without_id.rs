// An object type has an ID: an #[id] field, or id = Self::method.
// expect: mark the field holding the object's ID #[id], or give id = Self::method
use eventtrace_rs::object;

#[object(name = "inst")]
struct Inst {
    #[field]
    pc: u64,
}

fn main() {}
