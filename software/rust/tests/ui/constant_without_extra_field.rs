// A constant in #[event(...)] sets one of the object's extra_fields; this object declares none.
// expect: a constant in #[event(...)] sets one of the object's extra_fields
use eventtrace_rs::{Enum, events, object};

#[derive(Enum, Clone, Copy)]
enum Stage {
    Fetch = 0,
}

#[object(name = "inst")]
struct Inst {
    #[id]
    id: u64,
}

#[events(Inst)]
trait InstEvents {
    #[event(create, stage = Stage::Fetch)]
    fn fetch(&self, cycle: u64);
}

fn main() {}
