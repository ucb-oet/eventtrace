// An aborted_by field names what aborted the subject, so only an abort event has one.
// expect: #[aborted_by] names what aborted the subject: it needs #[event(abort)]
use eventtrace_rs::{Id, events, object};

#[object(name = "inst")]
struct Inst {
    #[id]
    id: u64,
}

#[events(Inst)]
trait InstEvents {
    #[event(complete)]
    fn retire(&self, cycle: u64, #[aborted_by] by: Id<Inst>);
}

fn main() {}
