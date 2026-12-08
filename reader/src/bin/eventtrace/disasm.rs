//! Instructions as text for a view's labels. A RISC-V core's go through rvdasm, as GNU objdump prints them with
//! `-M no-aliases`, for an ISA string such as rv32i or rv64gc: each instruction as it is encoded, a compressed one
//! under its own name, and no pseudo-instructions. Any other instruction set's go through a command its owner
//! provides, which reads `<pc> <bits>` lines in hex and answers each with the instruction's text, or an empty line.

use std::collections::HashMap;
use std::io::{BufRead, BufReader, Write};
use std::process::{Child, ChildStdin, ChildStdout, Command, Stdio};

use eventtrace_reader::{Error, Result};
use rvdasm::disassembler::{self, Xlen};

use crate::view::Disassemble;

/// A disassembler for one view, which keeps each instruction's text by its bits and PC.
pub struct Disassembler {
    decoder: Decoder,
    cache: HashMap<(u64, u64), String>,
}

/// Where an instruction's text comes from.
enum Decoder {
    /// rvdasm, for a RISC-V core, with whether the core has the C extension.
    Riscv { rvdasm: disassembler::Disassembler, compressed: bool },
    /// A command kept running, named by its program, asked one instruction at a time. `stdin` is taken when it is
    /// dropped, to let the command finish.
    Command { program: String, child: Child, stdin: Option<ChildStdin>, stdout: BufReader<ChildStdout> },
}

impl Disassembler {
    /// The disassembler a view's `disassemble` names: rvdasm for its `isa`, or its `command`, started now. Fails
    /// unless it names exactly one, if the ISA string does not start with rv32 or rv64, or if the command cannot start.
    pub fn new(disassemble: &Disassemble) -> Result<Self> {
        let decoder = match (&disassemble.isa, &disassemble.command) {
            (Some(isa), None) => riscv(isa)?,
            (None, Some(command)) => run(command)?,
            _ => return Err(Error("a view's disassemble gives isa or command, exactly one of them".to_string())),
        };
        Ok(Disassembler { decoder, cache: HashMap::new() })
    }

    /// The instruction `bits` at `pc` as text, or "unknown 0x..." if it does not decode. A RISC-V instruction's
    /// PC-relative target is its absolute address. Fails if the command stops answering.
    pub fn text(&mut self, bits: u64, pc: u64) -> Result<&str> {
        if !self.cache.contains_key(&(bits, pc)) {
            let text = self.decoder.text(bits, pc)?;
            self.cache.insert((bits, pc), text);
        }
        Ok(&self.cache[&(bits, pc)])
    }
}

/// rvdasm for the ISA string `isa`, of which only XLEN and the C extension matter.
fn riscv(isa: &str) -> Result<Decoder> {
    let isa = isa.to_lowercase();
    let xlen = match isa.get(..4) {
        Some("rv32") => Xlen::XLEN32,
        Some("rv64") => Xlen::XLEN64,
        _ => return Err(Error(format!("ISA string {isa} does not start with rv32 or rv64"))),
    };
    // Only the C extension changes how instructions decode, since rvdasm knows every other extension at once.
    let compressed = isa[4..].split('_').next().unwrap_or("").contains('c');
    Ok(Decoder::Riscv { rvdasm: disassembler::Disassembler::new(xlen), compressed })
}

/// `command`, a program and its arguments, started with pipes to ask it about instructions. The program is found on
/// PATH unless it is a path.
fn run(command: &[String]) -> Result<Decoder> {
    let Some((program, args)) = command.split_first() else {
        return Err(Error("a view's disassemble command is empty".to_string()));
    };
    let mut child = Command::new(program)
        .args(args)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()
        .map_err(|e| Error(format!("cannot run the disassembler {program}: {e}")))?;
    let stdin = child.stdin.take();
    let stdout = BufReader::new(child.stdout.take().expect("stdout is piped"));
    Ok(Decoder::Command { program: program.clone(), child, stdin, stdout })
}

impl Decoder {
    /// The text of `bits` at `pc`, as `Disassembler::text` describes it, without the cache.
    fn text(&mut self, bits: u64, pc: u64) -> Result<String> {
        match self {
            Decoder::Riscv { rvdasm, compressed } => {
                // With the C extension, an instruction whose low two bits are not 11 is compressed, in the low half;
                // without it, there is no such instruction.
                let size = if bits & 3 == 3 { 4 } else { 2 };
                let unknown = || format!("unknown 0x{bits:0width$x}", width = 2 * size);
                if size == 2 && !*compressed {
                    return Ok(unknown());
                }
                let word = if size == 2 { bits & 0xffff } else { bits & 0xffff_ffff };
                Ok(rvdasm.disassmeble_one(word as u32).map_or_else(unknown, |insn| insn.asm_no_aliases(pc)))
            }
            Decoder::Command { program, stdin, stdout, .. } => {
                // The error for a command that stopped answering, or never could.
                let stopped = |e: String| Error(format!("the disassembler {program} stopped answering: {e}"));
                let stdin = stdin.as_mut().expect("stdin is kept until the decoder is dropped");
                writeln!(stdin, "{pc:x} {bits:x}").and_then(|()| stdin.flush()).map_err(|e| stopped(e.to_string()))?;
                let mut line = String::new();
                match stdout.read_line(&mut line) {
                    Ok(0) => Err(stopped("it exited".to_string())),
                    Ok(_) => {
                        let text = line.trim_end_matches(['\n', '\r']);
                        Ok(if text.is_empty() { format!("unknown 0x{bits:x}") } else { text.to_string() })
                    }
                    Err(e) => Err(stopped(e.to_string())),
                }
            }
        }
    }
}

impl Drop for Decoder {
    /// Closes a command's input, so it finishes, and waits for it.
    fn drop(&mut self) {
        if let Decoder::Command { child, stdin, .. } = self {
            drop(stdin.take());
            let _ = child.wait();
        }
    }
}
