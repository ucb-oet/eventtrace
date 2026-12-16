// An event without a subject cannot create or end one.
// expect: an event without a subject has no lifecycle
use eventtrace_rs::events;

#[events(name = "Registers")]
trait RegisterEvents {
    #[event(create)]
    fn write(&self, cycle: u64, index: u8);
}

fn main() {}
