// An object with a parent records it in its create event.
// expect: the create event records the parent: add packet
use eventtrace_rs::{events, object};

#[object(name = "packet")]
struct Packet {
    #[id]
    id: u64,
}

#[object(name = "inst")]
struct Inst {
    #[id]
    id: u64,
    #[parent(Packet)]
    packet: u64,
}

#[events(Inst)]
trait InstEvents {
    #[event(create)]
    fn fetch(&self, cycle: u64);
}

fn main() {}
