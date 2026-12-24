// A blocked_by field names what a blocked subject waits on, so only a blocking event has one.
// expect: #[blocked_by] names what a blocked subject waits on: it needs #[event(blocks)]
use eventtrace_rs::{Id, events, object};

#[object(name = "inst")]
struct Inst {
    #[id]
    id: u64,
}

#[events(Inst)]
trait InstEvents {
    #[event]
    fn stall(&self, cycle: u64, #[blocked_by] by: Id<Inst>);
}

fn main() {}
