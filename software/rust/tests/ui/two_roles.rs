// An event has at most one field with a role.
// expect: an event has at most one field with a role
use eventtrace_rs::{Id, events, object};

#[object(name = "inst")]
struct Inst {
    #[id]
    id: u64,
}

#[events(Inst)]
trait InstEvents {
    #[event(blocks)]
    fn stall(&self, cycle: u64, #[blocked_by] by: Id<Inst>, #[blocked_by] also: Id<Inst>);
}

fn main() {}
