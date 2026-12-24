// Every record already has a cycle, an event ID, a site ID, and a subject, so no field takes those names.
// expect: subject is a reserved name: every record already has cycle, event_id, site_id, subject
use eventtrace_rs::{events, object};

#[object(name = "inst")]
struct Inst {
    #[id]
    id: u64,
}

#[events(Inst)]
trait InstEvents {
    #[event]
    fn issue(&self, cycle: u64, subject: u8);
}

fn main() {}
