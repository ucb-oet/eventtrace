// A field the object holds is read from it: obj.et() does not take it.
// expect: E0061
use eventtrace_rs::{events, object};

#[object(name = "inst")]
struct Inst {
    #[id]
    id: u64,
    #[field]
    pc: u64,
}

#[events(Inst)]
trait InstEvents {
    #[event(create)]
    fn fetch(&self, cycle: u64, pc: u64);
}

fn main() {
    let inst = Inst { id: 1, pc: 0x100 };
    inst.et().fetch(1, 0x100);
}
