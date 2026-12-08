//! A minimal JDWP (Java Debug Wire Protocol) client: the commands an Oracle PL/SQL session
//! answers once `DBMS_DEBUG_JDWP.CONNECT_TCP` attached it to us.
//!
//! Packets are `length u32, id u32, flags u8` followed by `command set u8, command u8` (a
//! command) or `error code u16` (a reply, flag 0x80). Object, reference type, method and field
//! ids have the sizes the VM answers to `IDSizes`; frame ids too.

use crate::errors::debugger_protocol;
use gogosql_abstractions::GgsResult;
use std::collections::VecDeque;
use std::io::{Read, Write};

pub const HANDSHAKE: &[u8] = b"JDWP-Handshake";

/// The most event packets queued while a command waits for its reply.
pub const MAX_QUEUED_EVENTS: usize = 1024;

/// Command sets and commands used here.
pub mod cmd {
    pub const VM: u8 = 1;
    pub const VM_ID_SIZES: u8 = 7;
    pub const VM_DISPOSE: u8 = 6;
    pub const VM_RESUME: u8 = 9;
    pub const VM_EXIT: u8 = 10;
    pub const VM_CREATE_STRING: u8 = 11;
    pub const REF_TYPE: u8 = 2;
    pub const REF_SIGNATURE: u8 = 1;
    pub const REF_FIELDS: u8 = 4;
    pub const REF_METHODS: u8 = 5;
    pub const METHOD: u8 = 6;
    pub const METHOD_LINE_TABLE: u8 = 1;
    pub const METHOD_VARIABLE_TABLE: u8 = 2;
    pub const OBJECT: u8 = 9;
    pub const OBJECT_REFERENCE_TYPE: u8 = 1;
    pub const OBJECT_GET_VALUES: u8 = 2;
    pub const OBJECT_SET_VALUES: u8 = 3;
    pub const STRING: u8 = 10;
    pub const STRING_VALUE: u8 = 1;
    pub const THREAD: u8 = 11;
    pub const THREAD_FRAMES: u8 = 6;
    pub const EVENT_REQUEST: u8 = 15;
    pub const EVENT_SET: u8 = 1;
    pub const EVENT_CLEAR: u8 = 2;
    pub const STACK_FRAME: u8 = 16;
    pub const FRAME_GET_VALUES: u8 = 1;
    pub const EVENT: u8 = 64;
    pub const EVENT_COMPOSITE: u8 = 100;
}

/// Event kinds.
pub mod kind {
    pub const SINGLE_STEP: u8 = 1;
    pub const BREAKPOINT: u8 = 2;
    pub const CLASS_PREPARE: u8 = 8;
    pub const VM_START: u8 = 90;
    pub const VM_DEATH: u8 = 99;
}

pub const SUSPEND_ALL: u8 = 2;
pub const STEP_LINE: i32 = 1;
pub const STEP_INTO: i32 = 0;
pub const STEP_OVER: i32 = 1;

/// The sizes of the variable-length ids.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct IdSizes {
    pub field: usize,
    pub method: usize,
    pub object: usize,
    pub reference: usize,
    pub frame: usize,
}

impl Default for IdSizes {
    fn default() -> Self {
        Self {
            field: 8,
            method: 8,
            object: 8,
            reference: 8,
            frame: 8,
        }
    }
}

/// An id as it travels (its size known to the reader).
pub type Id = u64;

/// A code location: the class, the method and the code index (for Oracle, the line).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct Location {
    pub type_tag: u8,
    pub class: Id,
    pub method: Id,
    pub index: u64,
}

/// A tagged value.
#[derive(Debug, Clone, PartialEq)]
pub enum JValue {
    Object { tag: u8, id: Id },
    Int(i64),
    Float(f64),
    Bool(bool),
    Void,
}

/// One event of a composite event packet.
#[derive(Debug, Clone, PartialEq)]
pub enum Event {
    VmStart {
        thread: Id,
    },
    VmDeath,
    ClassPrepare {
        thread: Id,
        class: Id,
        signature: String,
    },
    /// A breakpoint or a step.
    Stop {
        request: i32,
        thread: Id,
        location: Location,
    },
    Other(u8),
}

/// Writes the body of a command.
#[derive(Default)]
pub struct Out {
    pub bytes: Vec<u8>,
    sizes: IdSizes,
}

impl Out {
    pub fn new(sizes: IdSizes) -> Self {
        Self {
            bytes: Vec::new(),
            sizes,
        }
    }
    pub fn u8(mut self, v: u8) -> Self {
        self.bytes.push(v);
        self
    }
    pub fn i32(mut self, v: i32) -> Self {
        self.bytes.extend_from_slice(&v.to_be_bytes());
        self
    }
    pub fn u64(mut self, v: u64) -> Self {
        self.bytes.extend_from_slice(&v.to_be_bytes());
        self
    }
    fn id(mut self, v: Id, size: usize) -> Self {
        self.bytes.extend_from_slice(&v.to_be_bytes()[8 - size..]);
        self
    }
    pub fn object(self, v: Id) -> Self {
        let s = self.sizes.object;
        self.id(v, s)
    }
    pub fn reference(self, v: Id) -> Self {
        let s = self.sizes.reference;
        self.id(v, s)
    }
    pub fn method(self, v: Id) -> Self {
        let s = self.sizes.method;
        self.id(v, s)
    }
    pub fn field(self, v: Id) -> Self {
        let s = self.sizes.field;
        self.id(v, s)
    }
    pub fn frame(self, v: Id) -> Self {
        let s = self.sizes.frame;
        self.id(v, s)
    }
    pub fn string(mut self, v: &str) -> Self {
        self = self.i32(v.len() as i32);
        self.bytes.extend_from_slice(v.as_bytes());
        self
    }
    pub fn location(self, l: &Location) -> Self {
        self.u8(l.type_tag)
            .reference(l.class)
            .method(l.method)
            .u64(l.index)
    }
}

/// Reads the body of a reply or an event.
pub struct In<'a> {
    bytes: &'a [u8],
    at: usize,
    sizes: IdSizes,
}

fn short() -> gogosql_abstractions::GgsError {
    debugger_protocol("packet too short")
}

impl<'a> In<'a> {
    pub fn new(bytes: &'a [u8], sizes: IdSizes) -> Self {
        Self {
            bytes,
            at: 0,
            sizes,
        }
    }
    fn take(&mut self, n: usize) -> GgsResult<&'a [u8]> {
        let end = self.at.checked_add(n).ok_or_else(short)?;
        let slice = self.bytes.get(self.at..end).ok_or_else(short)?;
        self.at = end;
        Ok(slice)
    }
    pub fn u8(&mut self) -> GgsResult<u8> {
        Ok(self.take(1)?[0])
    }
    pub fn i32(&mut self) -> GgsResult<i32> {
        Ok(i32::from_be_bytes(self.take(4)?.try_into().unwrap()))
    }
    pub fn u64(&mut self) -> GgsResult<u64> {
        Ok(u64::from_be_bytes(self.take(8)?.try_into().unwrap()))
    }
    fn id(&mut self, size: usize) -> GgsResult<Id> {
        Ok(self
            .take(size)?
            .iter()
            .fold(0u64, |acc, b| (acc << 8) | u64::from(*b)))
    }
    pub fn object(&mut self) -> GgsResult<Id> {
        self.id(self.sizes.object)
    }
    pub fn reference(&mut self) -> GgsResult<Id> {
        self.id(self.sizes.reference)
    }
    pub fn method(&mut self) -> GgsResult<Id> {
        self.id(self.sizes.method)
    }
    pub fn field(&mut self) -> GgsResult<Id> {
        self.id(self.sizes.field)
    }
    pub fn frame(&mut self) -> GgsResult<Id> {
        self.id(self.sizes.frame)
    }
    pub fn string(&mut self) -> GgsResult<String> {
        let n = usize::try_from(self.i32()?).map_err(|_| short())?;
        Ok(String::from_utf8_lossy(self.take(n)?).into_owned())
    }
    /// A list's length. It comes from the wire, and collecting a list sizes its vector from
    /// it up front: every element takes at least one byte, so a count larger than what is left
    /// of the packet is refused before a garbage value can ask for gigabytes (an allocation
    /// failure aborts the app).
    pub fn count(&mut self) -> GgsResult<usize> {
        let n = usize::try_from(self.i32()?).map_err(|_| short())?;
        if n > self.bytes.len() - self.at {
            return Err(short());
        }
        Ok(n)
    }
    pub fn location(&mut self) -> GgsResult<Location> {
        Ok(Location {
            type_tag: self.u8()?,
            class: self.reference()?,
            method: self.method()?,
            index: self.u64()?,
        })
    }
    /// A value whose tag precedes it.
    pub fn tagged(&mut self) -> GgsResult<JValue> {
        let tag = self.u8()?;
        self.untagged(tag)
    }
    /// A value of a known tag.
    pub fn untagged(&mut self, tag: u8) -> GgsResult<JValue> {
        Ok(match tag {
            b'B' => JValue::Int(i64::from(self.take(1)?[0] as i8)),
            b'Z' => JValue::Bool(self.take(1)?[0] != 0),
            b'C' | b'S' => {
                let b = self.take(2)?;
                JValue::Int(i64::from(i16::from_be_bytes([b[0], b[1]])))
            }
            b'I' => JValue::Int(i64::from(self.i32()?)),
            b'J' => JValue::Int(self.u64()? as i64),
            b'F' => JValue::Float(f64::from(f32::from_bits(self.i32()? as u32))),
            b'D' => JValue::Float(f64::from_bits(self.u64()?)),
            b'V' => JValue::Void,
            _ => JValue::Object {
                tag,
                id: self.object()?,
            },
        })
    }
}

/// Reads a composite event packet's body.
pub fn parse_events(body: &[u8], sizes: IdSizes) -> GgsResult<(u8, Vec<Event>)> {
    let mut r = In::new(body, sizes);
    let policy = r.u8()?;
    let n = r.count()?;
    // The count comes from the wire: the list grows with the events actually read, so a
    // garbage count cannot ask for gigabytes up front (an allocation failure aborts the app).
    let mut events = Vec::new();
    for _ in 0..n {
        let k = r.u8()?;
        let request = r.i32()?;
        events.push(match k {
            kind::VM_START => Event::VmStart {
                thread: r.object()?,
            },
            kind::VM_DEATH => Event::VmDeath,
            kind::CLASS_PREPARE => {
                let thread = r.object()?;
                let _tag = r.u8()?;
                let class = r.reference()?;
                let signature = r.string()?;
                let _status = r.i32()?;
                Event::ClassPrepare {
                    thread,
                    class,
                    signature,
                }
            }
            kind::BREAKPOINT | kind::SINGLE_STEP => Event::Stop {
                request,
                thread: r.object()?,
                location: r.location()?,
            },
            // Unknown layouts end the parse: the rest cannot be read.
            other => {
                events.push(Event::Other(other));
                break;
            }
        });
    }
    Ok((policy, events))
}

/// Builds a command packet.
pub fn command_packet(id: u32, set: u8, command: u8, body: &[u8]) -> Vec<u8> {
    let mut p = Vec::with_capacity(11 + body.len());
    p.extend_from_slice(&(11 + body.len() as u32).to_be_bytes());
    p.extend_from_slice(&id.to_be_bytes());
    p.push(0);
    p.push(set);
    p.push(command);
    p.extend_from_slice(body);
    p
}

/// A raw packet: id, flags, and the bytes after the header (command set and command, or
/// error code, then the body).
pub struct Packet {
    pub id: u32,
    pub flags: u8,
    pub rest: Vec<u8>,
}

impl Packet {
    pub fn is_reply(&self) -> bool {
        self.flags & 0x80 != 0
    }
}

pub fn read_packet(stream: &mut impl Read) -> GgsResult<Packet> {
    let mut head = [0u8; 9];
    stream
        .read_exact(&mut head)
        .map_err(|e| debugger_protocol(format!("connection lost ({e})")))?;
    let len = u32::from_be_bytes(head[0..4].try_into().unwrap()) as usize;
    let id = u32::from_be_bytes(head[4..8].try_into().unwrap());
    let body = len.checked_sub(9).ok_or_else(short)?;
    // The length comes from the wire: memory grows only with the bytes actually received, so a
    // garbage length from a wrong port cannot allocate gigabytes up front.
    let mut rest = Vec::with_capacity(body.min(64 * 1024));
    stream
        .take(body as u64)
        .read_to_end(&mut rest)
        .map_err(|e| debugger_protocol(format!("connection lost ({e})")))?;
    if rest.len() != body {
        return Err(debugger_protocol("connection lost (truncated packet)"));
    }
    Ok(Packet {
        id,
        flags: head[8],
        rest,
    })
}

/// A JDWP conversation over a stream: commands wait for their reply, events arriving meanwhile
/// are queued.
pub struct Client<S: Read + Write> {
    stream: S,
    next_id: u32,
    pub sizes: IdSizes,
    events: VecDeque<Vec<u8>>,
}

impl Client<std::net::TcpStream> {
    /// Sets how long a read may wait (`None`: no limit).
    pub fn set_read_timeout(&self, limit: Option<std::time::Duration>) -> GgsResult<()> {
        self.stream
            .set_read_timeout(limit)
            .map_err(debugger_protocol)
    }
}

impl<S: Read + Write> Client<S> {
    /// Exchanges the handshake and reads the id sizes.
    pub fn open(mut stream: S) -> GgsResult<Self> {
        let io = |e: std::io::Error| debugger_protocol(format!("handshake: {e}"));
        stream.write_all(HANDSHAKE).map_err(io)?;
        let mut answer = [0u8; 14];
        stream.read_exact(&mut answer).map_err(io)?;
        if answer != HANDSHAKE {
            return Err(debugger_protocol("bad handshake"));
        }
        let mut client = Self {
            stream,
            next_id: 1,
            sizes: IdSizes::default(),
            events: VecDeque::new(),
        };
        let reply = client.command(cmd::VM, cmd::VM_ID_SIZES, &[])?;
        let mut r = In::new(&reply, client.sizes);
        // The sizes come from the peer: an id is at most 8 bytes (`Id` is a `u64`), so anything
        // else would overflow the id readers and writers.
        let mut n = || {
            r.i32().and_then(|size| match size {
                1..=8 => Ok(size as usize),
                _ => Err(debugger_protocol(format!("unsupported id size {size}"))),
            })
        };
        client.sizes = IdSizes {
            field: n()?,
            method: n()?,
            object: n()?,
            reference: n()?,
            frame: n()?,
        };
        Ok(client)
    }

    pub fn out(&self) -> Out {
        Out::new(self.sizes)
    }

    /// Sends a command and answers its reply body.
    pub fn command(&mut self, set: u8, command: u8, body: &[u8]) -> GgsResult<Vec<u8>> {
        let id = self.next_id;
        self.next_id = self.next_id.wrapping_add(1);
        self.stream
            .write_all(&command_packet(id, set, command, body))
            .map_err(debugger_protocol)?;
        loop {
            let packet = read_packet(&mut self.stream)?;
            if packet.is_reply() && packet.id == id {
                let (code, data) = match packet.rest.split_first_chunk::<2>() {
                    Some((code, data)) => (u16::from_be_bytes(*code), data),
                    None => return Err(short()),
                };
                if code != 0 {
                    return Err(debugger_protocol(format!(
                        "error {code} ({})",
                        error_name(code)
                    )));
                }
                return Ok(data.to_vec());
            }
            if !packet.is_reply() {
                // A peer flooding events before it replies must not grow memory without bound.
                if self.events.len() >= MAX_QUEUED_EVENTS {
                    return Err(debugger_protocol("too many events before a reply"));
                }
                self.events.push_back(packet.rest);
            }
        }
    }

    /// The next composite event (queued, or read from the stream).
    pub fn next_events(&mut self) -> GgsResult<(u8, Vec<Event>)> {
        let rest = match self.events.pop_front() {
            Some(r) => r,
            None => loop {
                let packet = read_packet(&mut self.stream)?;
                if !packet.is_reply() {
                    break packet.rest;
                }
            },
        };
        if rest.len() < 2 || rest[0] != cmd::EVENT || rest[1] != cmd::EVENT_COMPOSITE {
            return Ok((0, vec![Event::Other(0)]));
        }
        parse_events(&rest[2..], self.sizes)
    }

    pub fn resume(&mut self) -> GgsResult<()> {
        self.command(cmd::VM, cmd::VM_RESUME, &[]).map(|_| ())
    }

    /// Sets an event request; answers its id. `modifiers` are already encoded.
    pub fn set_request(&mut self, kind: u8, modifiers: &[Vec<u8>]) -> GgsResult<i32> {
        let mut out = self
            .out()
            .u8(kind)
            .u8(SUSPEND_ALL)
            .i32(modifiers.len() as i32);
        for m in modifiers {
            out.bytes.extend_from_slice(m);
        }
        let reply = self.command(cmd::EVENT_REQUEST, cmd::EVENT_SET, &out.bytes)?;
        In::new(&reply, self.sizes).i32()
    }

    pub fn clear_request(&mut self, kind: u8, request: i32) -> GgsResult<()> {
        let body = self.out().u8(kind).i32(request).bytes;
        self.command(cmd::EVENT_REQUEST, cmd::EVENT_CLEAR, &body)
            .map(|_| ())
    }

    /// A breakpoint at a location.
    pub fn set_breakpoint(&mut self, at: &Location) -> GgsResult<i32> {
        let modifier = self.out().u8(7).location(at).bytes;
        self.set_request(kind::BREAKPOINT, &[modifier])
    }

    /// A one-line step of `thread` (`STEP_INTO` or `STEP_OVER`).
    pub fn set_step(&mut self, thread: Id, depth: i32) -> GgsResult<i32> {
        let modifier = self
            .out()
            .u8(10)
            .object(thread)
            .i32(STEP_LINE)
            .i32(depth)
            .bytes;
        self.set_request(kind::SINGLE_STEP, &[modifier])
    }

    pub fn class_signature(&mut self, class: Id) -> GgsResult<String> {
        let body = self.out().reference(class).bytes;
        let reply = self.command(cmd::REF_TYPE, cmd::REF_SIGNATURE, &body)?;
        In::new(&reply, self.sizes).string()
    }

    /// `(method id, name, signature)` of a class.
    pub fn methods(&mut self, class: Id) -> GgsResult<Vec<(Id, String, String)>> {
        let body = self.out().reference(class).bytes;
        let reply = self.command(cmd::REF_TYPE, cmd::REF_METHODS, &body)?;
        let mut r = In::new(&reply, self.sizes);
        let n = r.count()?;
        (0..n)
            .map(|_| {
                let m = (r.method()?, r.string()?, r.string()?);
                r.i32()?;
                Ok(m)
            })
            .collect()
    }

    /// `(field id, name, signature)` of a class.
    pub fn fields(&mut self, class: Id) -> GgsResult<Vec<(Id, String, String)>> {
        let body = self.out().reference(class).bytes;
        let reply = self.command(cmd::REF_TYPE, cmd::REF_FIELDS, &body)?;
        let mut r = In::new(&reply, self.sizes);
        let n = r.count()?;
        (0..n)
            .map(|_| {
                let f = (r.field()?, r.string()?, r.string()?);
                r.i32()?;
                Ok(f)
            })
            .collect()
    }

    /// `(code index, line)` pairs of a method.
    pub fn line_table(&mut self, class: Id, method: Id) -> GgsResult<Vec<(u64, i64)>> {
        let body = self.out().reference(class).method(method).bytes;
        let reply = self.command(cmd::METHOD, cmd::METHOD_LINE_TABLE, &body)?;
        let mut r = In::new(&reply, self.sizes);
        r.u64()?;
        r.u64()?;
        let n = r.count()?;
        (0..n)
            .map(|_| Ok((r.u64()?, i64::from(r.i32()?))))
            .collect()
    }

    /// The argument count and the variables of a method.
    pub fn variable_table(&mut self, class: Id, method: Id) -> GgsResult<(i32, Vec<SlotVar>)> {
        let body = self.out().reference(class).method(method).bytes;
        let reply = self.command(cmd::METHOD, cmd::METHOD_VARIABLE_TABLE, &body)?;
        let mut r = In::new(&reply, self.sizes);
        let args = r.i32()?;
        let n = r.count()?;
        let vars = (0..n)
            .map(|_| {
                Ok(SlotVar {
                    code_index: r.u64()?,
                    name: r.string()?,
                    signature: r.string()?,
                    length: r.i32()? as u32 as u64,
                    slot: r.i32()?,
                })
            })
            .collect::<GgsResult<_>>()?;
        Ok((args, vars))
    }

    /// `(frame id, location)` of a suspended thread, innermost first.
    pub fn frames(&mut self, thread: Id) -> GgsResult<Vec<(Id, Location)>> {
        let body = self.out().object(thread).i32(0).i32(-1).bytes;
        let reply = self.command(cmd::THREAD, cmd::THREAD_FRAMES, &body)?;
        let mut r = In::new(&reply, self.sizes);
        let n = r.count()?;
        (0..n).map(|_| Ok((r.frame()?, r.location()?))).collect()
    }

    pub fn frame_values(
        &mut self,
        thread: Id,
        frame: Id,
        slots: &[(i32, u8)],
    ) -> GgsResult<Vec<JValue>> {
        let mut out = self
            .out()
            .object(thread)
            .frame(frame)
            .i32(slots.len() as i32);
        for (slot, tag) in slots {
            out = out.i32(*slot).u8(*tag);
        }
        let reply = self.command(cmd::STACK_FRAME, cmd::FRAME_GET_VALUES, &out.bytes)?;
        let mut r = In::new(&reply, self.sizes);
        let n = r.count()?;
        (0..n).map(|_| r.tagged()).collect()
    }

    pub fn object_class(&mut self, object: Id) -> GgsResult<Id> {
        let body = self.out().object(object).bytes;
        let reply = self.command(cmd::OBJECT, cmd::OBJECT_REFERENCE_TYPE, &body)?;
        let mut r = In::new(&reply, self.sizes);
        r.u8()?;
        r.reference()
    }

    pub fn object_values(&mut self, object: Id, fields: &[Id]) -> GgsResult<Vec<JValue>> {
        let mut out = self.out().object(object).i32(fields.len() as i32);
        for f in fields {
            out = out.field(*f);
        }
        let reply = self.command(cmd::OBJECT, cmd::OBJECT_GET_VALUES, &out.bytes)?;
        let mut r = In::new(&reply, self.sizes);
        let n = r.count()?;
        (0..n).map(|_| r.tagged()).collect()
    }

    /// Sets one field; `value` is the untagged encoding of the field's type.
    pub fn set_object_value(&mut self, object: Id, field: Id, value: &[u8]) -> GgsResult<()> {
        let mut out = self.out().object(object).i32(1).field(field);
        out.bytes.extend_from_slice(value);
        self.command(cmd::OBJECT, cmd::OBJECT_SET_VALUES, &out.bytes)
            .map(|_| ())
    }

    pub fn string_value(&mut self, object: Id) -> GgsResult<String> {
        let body = self.out().object(object).bytes;
        let reply = self.command(cmd::STRING, cmd::STRING_VALUE, &body)?;
        In::new(&reply, self.sizes).string()
    }

    pub fn create_string(&mut self, text: &str) -> GgsResult<Id> {
        let body = self.out().string(text).bytes;
        let reply = self.command(cmd::VM, cmd::VM_CREATE_STRING, &body)?;
        In::new(&reply, self.sizes).object()
    }
}

/// One entry of a method's variable table.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SlotVar {
    pub code_index: u64,
    pub name: String,
    pub signature: String,
    pub length: u64,
    pub slot: i32,
}

impl SlotVar {
    /// Whether the variable is in scope at a code index.
    pub fn visible_at(&self, index: u64) -> bool {
        index >= self.code_index && index < self.code_index.saturating_add(self.length.max(1))
    }
}

/// The line of a code index: the entry with the greatest index not past it.
pub fn line_of(table: &[(u64, i64)], index: u64) -> Option<i64> {
    table
        .iter()
        .filter(|(i, _)| *i <= index)
        .max_by_key(|(i, _)| *i)
        .map(|(_, l)| *l)
}

/// The code index where a line starts, if the line has code.
pub fn index_of_line(table: &[(u64, i64)], line: i64) -> Option<u64> {
    table
        .iter()
        .filter(|(_, l)| *l == line)
        .map(|(i, _)| *i)
        .min()
}

/// The names of JDWP error codes met in practice.
pub fn error_name(code: u16) -> &'static str {
    match code {
        10 => "invalid thread",
        13 => "thread not suspended",
        20 => "invalid object",
        21 => "invalid class",
        23 => "invalid method",
        24 => "invalid location",
        25 => "invalid field id",
        30 => "invalid frame id",
        34 => "type mismatch",
        35 => "invalid slot",
        41 => "duplicate",
        99 => "not implemented",
        100 => "null pointer",
        102 => "invalid event type",
        103 => "illegal argument",
        112 => "VM dead",
        506 => "invalid string",
        _ => "unknown",
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const SIZES: IdSizes = IdSizes {
        field: 4,
        method: 4,
        object: 4,
        reference: 4,
        frame: 8,
    };

    /// Replays canned bytes and swallows writes.
    struct Replay(std::io::Cursor<Vec<u8>>);
    impl Read for Replay {
        fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
            self.0.read(buf)
        }
    }
    impl Write for Replay {
        fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
            Ok(buf.len())
        }
        fn flush(&mut self) -> std::io::Result<()> {
            Ok(())
        }
    }

    fn packet(id: u32, flags: u8, rest: &[u8]) -> Vec<u8> {
        let mut out = ((rest.len() + 9) as u32).to_be_bytes().to_vec();
        out.extend_from_slice(&id.to_be_bytes());
        out.push(flags);
        out.extend_from_slice(rest);
        out
    }

    #[test]
    fn a_huge_event_count_with_a_short_body_is_an_error_not_an_abort() {
        // policy, then a count of i32::MAX and nothing else.
        let body = [0u8, 0x7F, 0xFF, 0xFF, 0xFF];
        assert!(parse_events(&body, SIZES).is_err());
    }

    #[test]
    fn a_list_count_past_the_packet_is_an_error_not_an_allocation() {
        // A method table claiming 2^31 entries in a reply of four bytes.
        let reply = [0x7F, 0xFF, 0xFF, 0xFF];
        assert!(In::new(&reply, SIZES).count().is_err());
        let fits = [0, 0, 0, 1, 9];
        assert_eq!(In::new(&fits, SIZES).count().unwrap(), 1);
    }

    #[test]
    fn id_sizes_above_eight_are_refused() {
        let mut bytes = HANDSHAKE.to_vec();
        let mut sizes = Vec::new();
        for size in [4i32, 4, 9, 4, 8] {
            sizes.extend_from_slice(&size.to_be_bytes());
        }
        let mut reply = vec![0, 0];
        reply.extend_from_slice(&sizes);
        bytes.extend(packet(1, 0x80, &reply));
        assert!(Client::open(Replay(std::io::Cursor::new(bytes))).is_err());
    }

    #[test]
    fn id_sizes_of_zero_are_refused() {
        let mut bytes = HANDSHAKE.to_vec();
        let mut reply = vec![0, 0];
        for size in [0i32, 4, 4, 4, 8] {
            reply.extend_from_slice(&size.to_be_bytes());
        }
        bytes.extend(packet(1, 0x80, &reply));
        assert!(Client::open(Replay(std::io::Cursor::new(bytes))).is_err());
    }

    #[test]
    fn a_flood_of_events_before_the_reply_is_refused() {
        let mut bytes = Vec::new();
        for _ in 0..=MAX_QUEUED_EVENTS {
            bytes.extend(packet(
                7,
                0,
                &[cmd::EVENT, cmd::EVENT_COMPOSITE, 0, 0, 0, 0, 0],
            ));
        }
        bytes.extend(packet(1, 0x80, &[0, 0]));
        let mut client = Client {
            stream: Replay(std::io::Cursor::new(bytes)),
            next_id: 1,
            sizes: SIZES,
            events: VecDeque::new(),
        };
        assert!(client.command(1, 1, &[]).is_err());
    }

    #[test]
    fn reply_without_error_code_is_an_error_not_a_panic() {
        // A 9-byte reply to command id 1: header only, no error code.
        let reply = vec![0, 0, 0, 9, 0, 0, 0, 1, 0x80];
        let mut client = Client {
            stream: Replay(std::io::Cursor::new(reply)),
            next_id: 1,
            sizes: SIZES,
            events: VecDeque::new(),
        };
        assert!(client.command(1, 1, &[]).is_err());
    }

    #[test]
    fn oversized_length_does_not_allocate_up_front() {
        // Claims ~4 GiB but sends three bytes: an error, with no huge allocation.
        let mut data: &[u8] = &[0xFF, 0xFF, 0xFF, 0xFF, 0, 0, 0, 1, 0x80, 1, 2, 3];
        assert!(read_packet(&mut data).is_err());
    }

    #[test]
    fn commands_are_framed() {
        let p = command_packet(7, 1, 9, &[0xAB]);
        assert_eq!(p, vec![0, 0, 0, 12, 0, 0, 0, 7, 0, 1, 9, 0xAB]);
        let body = Out::new(SIZES).object(3).frame(5).string("ab").bytes;
        assert_eq!(
            body,
            vec![0, 0, 0, 3, 0, 0, 0, 0, 0, 0, 0, 5, 0, 0, 0, 2, b'a', b'b']
        );
    }

    #[test]
    fn composite_events_are_read() {
        // ClassPrepare then Breakpoint, as an Oracle session sends them.
        let mut b = Out::new(SIZES).u8(2).i32(2);
        b = b
            .u8(kind::CLASS_PREPARE)
            .i32(1)
            .object(1)
            .u8(1)
            .reference(2)
            .string("L$Oracle/Procedure/IT/P;")
            .i32(7);
        b = b.u8(kind::BREAKPOINT).i32(4).object(1).location(&Location {
            type_tag: 1,
            class: 2,
            method: 3,
            index: 5,
        });
        let (policy, events) = parse_events(&b.bytes, SIZES).unwrap();
        assert_eq!(policy, 2);
        assert_eq!(
            events[0],
            Event::ClassPrepare {
                thread: 1,
                class: 2,
                signature: "L$Oracle/Procedure/IT/P;".into()
            }
        );
        assert!(matches!(
            events[1],
            Event::Stop { request: 4, thread: 1, location } if location.index == 5 && location.method == 3
        ));
        assert!(parse_events(&[2, 0, 0], SIZES).is_err());
    }

    #[test]
    fn values_and_tables() {
        let b = Out::new(SIZES)
            .u8(b'L')
            .object(9)
            .u8(b'I')
            .i32(-3)
            .u8(b'Z')
            .u8(1)
            .bytes;
        let mut r = In::new(&b, SIZES);
        assert_eq!(r.tagged().unwrap(), JValue::Object { tag: b'L', id: 9 });
        assert_eq!(r.tagged().unwrap(), JValue::Int(-3));
        assert_eq!(r.tagged().unwrap(), JValue::Bool(true));
        let table = [(1, 1), (2, 2), (5, 5), (8, 9)];
        assert_eq!(line_of(&table, 6), Some(5));
        assert_eq!(line_of(&table, 0), None);
        assert_eq!(index_of_line(&table, 9), Some(8));
        assert_eq!(index_of_line(&table, 4), None);
        let v = SlotVar {
            code_index: 5,
            name: "I".into(),
            signature: "L$Oracle/Builtin/PLS_INTEGER;".into(),
            length: 3,
            slot: 4,
        };
        assert!(v.visible_at(5) && v.visible_at(7) && !v.visible_at(8) && !v.visible_at(4));
    }

    #[test]
    fn a_session_is_driven_over_a_stream() {
        // A scripted VM: the handshake, then the IDSizes reply.
        struct Script {
            input: std::io::Cursor<Vec<u8>>,
            output: Vec<u8>,
        }
        impl Read for Script {
            fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
                self.input.read(buf)
            }
        }
        impl Write for Script {
            fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
                self.output.extend_from_slice(buf);
                Ok(buf.len())
            }
            fn flush(&mut self) -> std::io::Result<()> {
                Ok(())
            }
        }
        let mut input = HANDSHAKE.to_vec();
        // An event arriving before the reply is queued.
        let event = Out::new(SIZES).u8(0).i32(1).u8(kind::VM_DEATH).i32(0).bytes;
        let mut packet = vec![];
        packet.extend_from_slice(&((11 + event.len()) as u32).to_be_bytes());
        packet.extend_from_slice(&0u32.to_be_bytes());
        packet.extend_from_slice(&[0, cmd::EVENT, cmd::EVENT_COMPOSITE]);
        packet.extend_from_slice(&event);
        input.extend_from_slice(&packet);
        let sizes = Out::new(SIZES).i32(4).i32(4).i32(4).i32(4).i32(8).bytes;
        input.extend_from_slice(&((11 + sizes.len()) as u32).to_be_bytes());
        input.extend_from_slice(&1u32.to_be_bytes());
        input.extend_from_slice(&[0x80, 0, 0]);
        input.extend_from_slice(&sizes);
        let mut client = Client::open(Script {
            input: std::io::Cursor::new(input),
            output: vec![],
        })
        .unwrap();
        assert_eq!(client.sizes, SIZES);
        assert_eq!(client.next_events().unwrap().1, vec![Event::VmDeath]);
        assert!(client.stream.output.starts_with(HANDSHAKE));
    }
}
