// An event without a subject cannot create or end one.
use eventtrace_rs::events;

#[events(name = "Registers")]
trait RegisterEvents {
    #[event(create)]
    fn write(&self, cycle: u64, index: u8);
}

fn main() {}
