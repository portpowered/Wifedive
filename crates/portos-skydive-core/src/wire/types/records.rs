//! The fixed-size record a [`CommandUpdate`] is stored as in the decode arena.

use super::commands::{Command, CommandUpdate, Coord, DrawForm, Ink, InkStyle, Key, Point, Points, TaskAction, UpdateList, UpdateOp};
use crate::bounded::{ArenaRef, Full, Gen};
use crate::ids::{ID_MAX, IdStr};
use crate::time::NtpMs;

// Record layout (little-endian): op u8 | id len u8, id [u8; 64] | capture flag u8, u64 |
// command tag u8 (0 = none) | command fields. The largest command (`Unknown`/`Invalid`) needs 65
// bytes after its tag, so a record needs 1 + 65 + 9 + 1 + 65 = 141 bytes.
const _: () = assert!(UpdateList::RECORD_LEN >= 141);

struct Writer<'a> {
    buf: &'a mut [u8],
    pos: usize,
}

impl Writer<'_> {
    fn put(&mut self, bytes: &[u8]) -> Result<(), Full> {
        let end = self.pos.checked_add(bytes.len()).ok_or(Full)?;
        self.buf.get_mut(self.pos..end).ok_or(Full)?.copy_from_slice(bytes);
        self.pos = end;
        Ok(())
    }
    fn u8(&mut self, v: u8) -> Result<(), Full> {
        self.put(&[v])
    }
    fn u32(&mut self, v: u32) -> Result<(), Full> {
        self.put(&v.to_le_bytes())
    }
    fn u64(&mut self, v: u64) -> Result<(), Full> {
        self.put(&v.to_le_bytes())
    }
    fn f32(&mut self, v: f32) -> Result<(), Full> {
        self.put(&v.to_le_bytes())
    }
    fn f64(&mut self, v: f64) -> Result<(), Full> {
        self.put(&v.to_le_bytes())
    }
    fn id(&mut self, v: &IdStr) -> Result<(), Full> {
        let s = v.as_str().as_bytes();
        self.u8(u8::try_from(s.len()).map_err(|_| Full)?)?;
        let mut buf = [0u8; ID_MAX];
        buf.get_mut(..s.len()).ok_or(Full)?.copy_from_slice(s);
        self.put(&buf)
    }
    fn aref(&mut self, r: ArenaRef) -> Result<(), Full> {
        self.u32(r.off)?;
        self.u32(r.len)
    }
    fn opt_aref(&mut self, r: Option<ArenaRef>) -> Result<(), Full> {
        match r {
            Some(r) => {
                self.u8(1)?;
                self.aref(r)
            }
            None => self.put(&[0; 9]),
        }
    }
    fn opt_f64(&mut self, v: Option<f64>) -> Result<(), Full> {
        match v {
            Some(v) => {
                self.u8(1)?;
                self.f64(v)
            }
            None => self.put(&[0; 9]),
        }
    }
    fn key(&mut self, k: Key) -> Result<(), Full> {
        match k {
            Key::Named(r) => {
                self.u8(0)?;
                self.aref(r)
            }
            Key::Character(r) => {
                self.u8(1)?;
                self.aref(r)
            }
        }
    }
    fn coord(&mut self, c: Coord) -> Result<(), Full> {
        match c {
            Coord::Absolute(v) => {
                self.u8(0)?;
                self.f64(v)
            }
            Coord::Relative(v) => {
                self.u8(1)?;
                self.f64(v)
            }
        }
    }
}

/// A record could not be read back (wrong length or an unknown tag).
struct Corrupt;

struct Reader<'a> {
    /// The generation stamped on the references read (the arena the record lives in).
    generation: Gen,
    buf: &'a [u8],
    pos: usize,
}

impl<'a> Reader<'a> {
    fn take(&mut self, n: usize) -> Result<&'a [u8], Corrupt> {
        let end = self.pos.checked_add(n).ok_or(Corrupt)?;
        let s = self.buf.get(self.pos..end).ok_or(Corrupt)?;
        self.pos = end;
        Ok(s)
    }
    fn array<const K: usize>(&mut self) -> Result<[u8; K], Corrupt> {
        self.take(K)?.try_into().map_err(|_| Corrupt)
    }
    fn u8(&mut self) -> Result<u8, Corrupt> {
        Ok(u8::from_le_bytes(self.array()?))
    }
    fn u32(&mut self) -> Result<u32, Corrupt> {
        Ok(u32::from_le_bytes(self.array()?))
    }
    fn u64(&mut self) -> Result<u64, Corrupt> {
        Ok(u64::from_le_bytes(self.array()?))
    }
    fn f32(&mut self) -> Result<f32, Corrupt> {
        Ok(f32::from_le_bytes(self.array()?))
    }
    fn f64(&mut self) -> Result<f64, Corrupt> {
        Ok(f64::from_le_bytes(self.array()?))
    }
    fn id(&mut self) -> Result<IdStr, Corrupt> {
        let len = usize::from(self.u8()?);
        let buf = self.take(ID_MAX)?;
        let s = core::str::from_utf8(buf.get(..len).ok_or(Corrupt)?).map_err(|_| Corrupt)?;
        IdStr::new(s).map_err(|_| Corrupt)
    }
    fn aref(&mut self) -> Result<ArenaRef, Corrupt> {
        Ok(ArenaRef { off: self.u32()?, len: self.u32()?, generation: self.generation })
    }
    fn opt_aref(&mut self) -> Result<Option<ArenaRef>, Corrupt> {
        let flag = self.u8()?;
        let r = self.aref()?;
        Ok((flag == 1).then_some(r))
    }
    fn opt_f64(&mut self) -> Result<Option<f64>, Corrupt> {
        let flag = self.u8()?;
        let v = self.f64()?;
        Ok((flag == 1).then_some(v))
    }
    fn key(&mut self) -> Result<Key, Corrupt> {
        let tag = self.u8()?;
        let r = self.aref()?;
        match tag {
            0 => Ok(Key::Named(r)),
            1 => Ok(Key::Character(r)),
            _ => Err(Corrupt),
        }
    }
    fn coord(&mut self) -> Result<Coord, Corrupt> {
        let tag = self.u8()?;
        let v = self.f64()?;
        match tag {
            0 => Ok(Coord::Absolute(v)),
            1 => Ok(Coord::Relative(v)),
            _ => Err(Corrupt),
        }
    }
}

const OPS: [UpdateOp; 4] = [UpdateOp::Ready, UpdateOp::Begin, UpdateOp::Delta, UpdateOp::Cancelled];
const FORMS: [DrawForm; 10] = [
    DrawForm::Box,
    DrawForm::Fill,
    DrawForm::Rect,
    DrawForm::Line,
    DrawForm::Circle,
    DrawForm::Arc,
    DrawForm::Polyline,
    DrawForm::Label,
    DrawForm::Canvas,
    DrawForm::Platter,
];
const TASKS: [TaskAction; 3] = [TaskAction::Activate, TaskAction::Dismiss, TaskAction::Finish];

fn index_of<T: PartialEq>(table: &[T], v: &T) -> u8 {
    table.iter().position(|x| x == v).and_then(|i| u8::try_from(i).ok()).unwrap_or(u8::MAX)
}

impl CommandUpdate {
    /// Writes the fixed-size record into `out` (at least [`UpdateList::RECORD_LEN`] bytes).
    ///
    /// # Errors
    /// [`Full`] when `out` is too short.
    pub fn write(&self, out: &mut [u8]) -> Result<(), Full> {
        let mut w = Writer { buf: out, pos: 0 };
        w.u8(index_of(&OPS, &self.op))?;
        w.id(&self.command_id)?;
        // The flag byte: bit 0 a capture time follows, bit 1 the update begins typing.
        let typing = if self.begins_typing { 2 } else { 0 };
        w.u8(if self.capture.is_some() { 1 | typing } else { typing })?;
        w.u64(self.capture.map_or(0, |t| t.0))?;
        match &self.command {
            None => w.u8(0),
            Some(c) => write_command(&mut w, c),
        }
    }

    /// Reads a record written by [`Self::write`]; its references are stamped `generation`, that of
    /// the arena the record and its text live in.
    #[must_use]
    pub fn read(buf: &[u8], generation: Gen) -> Option<Self> {
        read_update(&mut Reader { generation, buf, pos: 0 }).ok()
    }
}

fn read_update(r: &mut Reader<'_>) -> Result<CommandUpdate, Corrupt> {
    let op = *OPS.get(usize::from(r.u8()?)).ok_or(Corrupt)?;
    let command_id = r.id()?;
    let flag = r.u8()?;
    let t = r.u64()?;
    let capture = (flag & 1 == 1).then_some(NtpMs(t));
    let command = read_command(r)?;
    Ok(CommandUpdate { op, command_id, capture, command, begins_typing: flag & 2 == 2 })
}

fn write_command(w: &mut Writer<'_>, c: &Command) -> Result<(), Full> {
    w.u8(command_tag(c))?;
    write_payload(w, c)
}

/// The record tag of each command; `read_command` reads the same table back.
const fn command_tag(c: &Command) -> u8 {
    match c {
        Command::Move { .. } => 1,
        Command::Click { .. } => 2,
        Command::Drag { .. } => 3,
        Command::Press { .. } => 4,
        Command::Hold { .. } => 5,
        Command::Release => 6,
        Command::Text { .. } => 7,
        Command::Hotkey { .. } => 8,
        Command::Scroll { .. } => 9,
        Command::Sleep { .. } => 10,
        Command::Wait { .. } => 11,
        Command::Stop => 12,
        Command::Hangup => 13,
        Command::Inspect => 14,
        Command::Confirm { .. } => 15,
        Command::ConfirmCancel => 16,
        Command::Ink(_) => 17,
        Command::Draw { .. } => 18,
        Command::Angle { .. } => 19,
        Command::AnnotationsClear => 20,
        Command::CanvasList => 21,
        Command::Task { .. } => 22,
        Command::Unknown { .. } => 23,
        Command::Invalid { .. } => 24,
    }
}

/// The fields of a command, after its tag.
fn write_payload(w: &mut Writer<'_>, c: &Command) -> Result<(), Full> {
    match *c {
        Command::Move { x, y } => {
            w.coord(x)?;
            w.coord(y)
        }
        Command::Click { button } | Command::Drag { button } => w.opt_aref(button),
        Command::Press { key } | Command::Hold { key } => w.key(key),
        Command::Text { text } => w.aref(text),
        Command::Hotkey { name, argument } => {
            w.aref(name)?;
            w.opt_aref(argument)
        }
        Command::Scroll { dx, dy } => {
            w.f64(dx)?;
            w.f64(dy)
        }
        Command::Sleep { ms } => w.f64(ms),
        Command::Wait { timestamp } => w.f64(timestamp),
        Command::Confirm { at, ms, action } => {
            write_point(w, at)?;
            w.opt_f64(ms)?;
            w.opt_aref(action)
        }
        Command::Ink(ink) => {
            w.opt_aref(ink.tool)?;
            w.aref(ink.points.0)?;
            w.opt_aref(ink.gesture)?;
            w.opt_aref(ink.color)?;
            w.opt_f64(ink.style.size())?;
            w.opt_f64(ink.style.speed())?;
            w.opt_aref(ink.text)
        }
        Command::Draw { form, points, text } => {
            w.u8(index_of(&FORMS, &form))?;
            w.aref(points.0)?;
            w.opt_aref(text)
        }
        Command::Angle { degrees } => w.f64(degrees),
        Command::Task { action, task_id } => {
            w.u8(index_of(&TASKS, &action))?;
            w.u64(task_id)
        }
        Command::Unknown { type_name } | Command::Invalid { type_name } => w.id(&type_name),
        Command::Release
        | Command::Stop
        | Command::Hangup
        | Command::Inspect
        | Command::ConfirmCancel
        | Command::AnnotationsClear
        | Command::CanvasList => Ok(()),
    }
}

fn write_point(w: &mut Writer<'_>, at: Option<Point>) -> Result<(), Full> {
    match at {
        Some(p) => {
            w.u8(1)?;
            w.f32(p.x)?;
            w.f32(p.y)
        }
        None => w.put(&[0; 9]),
    }
}

/// `None` for "no command".
fn read_command(r: &mut Reader<'_>) -> Result<Option<Command>, Corrupt> {
    let c = match r.u8()? {
        0 => return Ok(None),
        1 => Command::Move { x: r.coord()?, y: r.coord()? },
        2 => Command::Click { button: r.opt_aref()? },
        3 => Command::Drag { button: r.opt_aref()? },
        4 => Command::Press { key: r.key()? },
        5 => Command::Hold { key: r.key()? },
        6 => Command::Release,
        7 => Command::Text { text: r.aref()? },
        8 => Command::Hotkey { name: r.aref()?, argument: r.opt_aref()? },
        9 => Command::Scroll { dx: r.f64()?, dy: r.f64()? },
        10 => Command::Sleep { ms: r.f64()? },
        11 => Command::Wait { timestamp: r.f64()? },
        12 => Command::Stop,
        13 => Command::Hangup,
        14 => Command::Inspect,
        15 => {
            let flag = r.u8()?;
            let p = Point { x: r.f32()?, y: r.f32()? };
            Command::Confirm { at: (flag == 1).then_some(p), ms: r.opt_f64()?, action: r.opt_aref()? }
        }
        16 => Command::ConfirmCancel,
        17 => Command::Ink(Ink {
            tool: r.opt_aref()?,
            points: Points(r.aref()?),
            gesture: r.opt_aref()?,
            color: r.opt_aref()?,
            style: InkStyle::new(r.opt_f64()?, r.opt_f64()?),
            text: r.opt_aref()?,
        }),
        18 => {
            let form = *FORMS.get(usize::from(r.u8()?)).ok_or(Corrupt)?;
            Command::Draw { form, points: Points(r.aref()?), text: r.opt_aref()? }
        }
        19 => Command::Angle { degrees: r.f64()? },
        20 => Command::AnnotationsClear,
        21 => Command::CanvasList,
        22 => {
            let action = *TASKS.get(usize::from(r.u8()?)).ok_or(Corrupt)?;
            Command::Task { action, task_id: r.u64()? }
        }
        23 => Command::Unknown { type_name: r.id()? },
        24 => Command::Invalid { type_name: r.id()? },
        _ => return Err(Corrupt),
    };
    Ok(Some(c))
}
