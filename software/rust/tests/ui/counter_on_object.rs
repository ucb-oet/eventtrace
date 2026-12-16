// A counter has no subject: it is declared with #[events(name = "...")].
// expect: a counter has no subject: declare it in #[events(name = "...")]
use eventtrace_rs::{events, object};

#[object(name = "inst")]
struct Inst {
    #[id]
    id: u64,
}

#[events(Inst)]
trait InstEvents {
    #[event]
    fn sample(&self, cycle: u64, #[counter] value: u64);
}

fn main() {}
