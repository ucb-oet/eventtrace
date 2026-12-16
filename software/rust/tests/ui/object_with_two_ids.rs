// An object type has one ID.
// expect: an object has one ID: one #[id] field, or id = Self::method
use eventtrace_rs::object;

#[object(name = "inst", id = Self::trace_id)]
struct Inst {
    #[id]
    id: u64,
}

impl Inst {
    fn trace_id(&self) -> u64 {
        self.id
    }
}

fn main() {}
