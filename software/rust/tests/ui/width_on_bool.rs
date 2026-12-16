// #[width(n)] narrows an integer, to at most its type's width.
// expect: #[width(n)] needs an integer field, and n from 1 to its type's width
use eventtrace_rs::{events, object};

#[object(name = "inst")]
struct Inst {
    #[id]
    id: u64,
}

#[events(Inst)]
trait InstEvents {
    #[event]
    fn mark(&self, cycle: u64, #[width(4)] taken: bool);
}

fn main() {}
