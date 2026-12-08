// An event field named after an object field has the object field's type.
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
    #[event(create)]
    fn fetch(&self, cycle: u64, pc: u32);
}

fn main() {}
