// An event without a subject has no one to block, so it begins no wait.
// expect: an event without a subject begins no wait, so it cannot block
use eventtrace_rs::events;

#[events(name = "Registers")]
trait RegisterEvents {
    #[event(blocks)]
    fn write(&self, cycle: u64, index: u8);
}

fn main() {}
