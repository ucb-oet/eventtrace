// A constant in #[event(...)] cannot set a field the object holds.
// expect: a field the object holds is read from it, not set by a constant
use eventtrace_rs::{events, object};

#[object(name = "inst")]
struct Inst {
    #[id]
    id: u64,
    #[field]
    pc: u64,
}

#[events(Inst)]
trait InstEvents {
    #[event(create, pc = 0)]
    fn fetch(&self, cycle: u64);
}

fn main() {}
