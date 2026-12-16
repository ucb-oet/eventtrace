// A role names an object, so its field is an Id.
// expect: a role names an object: give the field an Id type
use eventtrace_rs::{events, object};

#[object(name = "inst")]
struct Inst {
    #[id]
    id: u64,
}

#[events(Inst)]
trait InstEvents {
    #[event(blocks)]
    fn stall(&self, cycle: u64, #[blocked_by] by: u64);
}

fn main() {}
