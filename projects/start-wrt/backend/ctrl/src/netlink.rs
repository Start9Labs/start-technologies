//! Request and reply exchanges with the kernel over netlink.

use std::io;
use std::os::fd::{AsRawFd, OwnedFd};

use nix::errno::Errno;
use nix::sys::socket::{
    bind, recv, send, setsockopt, socket, sockopt, AddressFamily, MsgFlags, NetlinkAddr, SockFlag,
    SockProtocol, SockType,
};
use nix::sys::time::{TimeVal, TimeValLike};

const HEADER: usize = 16;
#[cfg(test)]
pub(crate) const NLA_F_NESTED: u16 = 0x8000;
const NLA_TYPE_MASK: u16 = 0x3fff;

/// A blocking socket that exchanges one request at a time.
pub(crate) struct Socket {
    fd: OwnedFd,
    sequence: u32,
    buffer: Vec<u8>,
}

impl Socket {
    pub(crate) fn open(protocol: SockProtocol) -> io::Result<Self> {
        let fd = socket(
            AddressFamily::Netlink,
            SockType::Raw,
            SockFlag::SOCK_CLOEXEC,
            protocol,
        )?;
        bind(fd.as_raw_fd(), &NetlinkAddr::new(0, 0))?;
        setsockopt(&fd, sockopt::ReceiveTimeout, &TimeVal::seconds(5))?;
        Ok(Self {
            fd,
            sequence: 0,
            buffer: vec![0; 1 << 16],
        })
    }

    /// Returns the payloads of the replies, or the kernel's errno.
    pub(crate) fn request(
        &mut self,
        kind: u16,
        dump: bool,
        payload: &[u8],
    ) -> io::Result<Result<Vec<Vec<u8>>, Errno>> {
        self.sequence = self.sequence.wrapping_add(1);
        let flags = libc::NLM_F_REQUEST
            | if dump {
                libc::NLM_F_DUMP
            } else {
                libc::NLM_F_ACK
            };
        let message = encode(kind, flags as u16, self.sequence, payload);
        retry(|| send(self.fd.as_raw_fd(), &message, MsgFlags::empty()))?;
        let mut replies = Vec::new();
        loop {
            let length = retry(|| recv(self.fd.as_raw_fd(), &mut self.buffer, MsgFlags::empty()))?;
            for reply in messages(&self.buffer[..length]) {
                if reply.sequence != self.sequence {
                    continue;
                }
                match i32::from(reply.kind) {
                    libc::NLMSG_ERROR | libc::NLMSG_DONE => {
                        let code = reply
                            .payload
                            .get(..4)
                            .map_or(0, |code| i32::from_ne_bytes(code.try_into().unwrap()));
                        return Ok(match code {
                            0 => Ok(replies),
                            code => Err(Errno::from_raw(-code)),
                        });
                    }
                    _ => replies.push(reply.payload.to_vec()),
                }
            }
        }
    }
}

fn retry<T>(mut call: impl FnMut() -> nix::Result<T>) -> io::Result<T> {
    loop {
        match call() {
            Err(Errno::EINTR) => continue,
            result => return result.map_err(io::Error::from),
        }
    }
}

fn encode(kind: u16, flags: u16, sequence: u32, payload: &[u8]) -> Vec<u8> {
    let mut message = Vec::with_capacity(HEADER + payload.len());
    message.extend(((HEADER + payload.len()) as u32).to_ne_bytes());
    message.extend(kind.to_ne_bytes());
    message.extend(flags.to_ne_bytes());
    message.extend(sequence.to_ne_bytes());
    message.extend(0u32.to_ne_bytes());
    message.extend(payload);
    message
}

struct Message<'a> {
    kind: u16,
    sequence: u32,
    payload: &'a [u8],
}

/// Stops at the first malformed header.
fn messages<'a>(mut buffer: &'a [u8]) -> impl Iterator<Item = Message<'a>> {
    std::iter::from_fn(move || {
        let current: &'a [u8] = buffer;
        let length = u32::from_ne_bytes(current.get(..4)?.try_into().ok()?) as usize;
        if length < HEADER || length > current.len() {
            return None;
        }
        buffer = current.get(align(length)..).unwrap_or_default();
        Some(Message {
            kind: u16::from_ne_bytes(current[4..6].try_into().ok()?),
            sequence: u32::from_ne_bytes(current[8..12].try_into().ok()?),
            payload: &current[HEADER..length],
        })
    })
}

fn align(length: usize) -> usize {
    (length + 3) & !3
}

pub(crate) struct Attribute<'a> {
    /// Without the nested and byte-order flags.
    pub kind: u16,
    pub value: &'a [u8],
    /// The header and value, unpadded.
    pub raw: &'a [u8],
}

/// Stops at the first malformed attribute.
pub(crate) fn attributes<'a>(mut data: &'a [u8]) -> impl Iterator<Item = Attribute<'a>> {
    std::iter::from_fn(move || {
        let current: &'a [u8] = data;
        let length = u16::from_ne_bytes(current.get(..2)?.try_into().ok()?) as usize;
        if length < 4 || length > current.len() {
            return None;
        }
        data = current.get(align(length)..).unwrap_or_default();
        Some(Attribute {
            kind: u16::from_ne_bytes(current[2..4].try_into().ok()?) & NLA_TYPE_MASK,
            value: &current[4..length],
            raw: &current[..length],
        })
    })
}

pub(crate) fn attribute<'a>(data: &'a [u8], kind: u16) -> Option<Attribute<'a>> {
    attributes(data).find(|a| a.kind == kind)
}

#[cfg(test)]
pub(crate) fn push_attribute(buffer: &mut Vec<u8>, kind: u16, value: &[u8]) {
    buffer.extend(((4 + value.len()) as u16).to_ne_bytes());
    buffer.extend(kind.to_ne_bytes());
    push_raw(buffer, value);
}

/// Appends an attribute already encoded, padding it.
pub(crate) fn push_raw(buffer: &mut Vec<u8>, raw: &[u8]) {
    buffer.extend(raw);
    buffer.resize(align(buffer.len()), 0);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn messages_follow_their_aligned_lengths() {
        let mut buffer = encode(20, 0, 7, &[1, 2, 3]);
        buffer.resize(align(buffer.len()), 0);
        buffer.extend(encode(libc::NLMSG_DONE as u16, 0, 7, &0i32.to_ne_bytes()));
        let parsed: Vec<_> = messages(&buffer)
            .map(|m| (m.kind, m.sequence, m.payload.to_vec()))
            .collect();
        assert_eq!(
            parsed,
            [
                (20, 7, vec![1, 2, 3]),
                (libc::NLMSG_DONE as u16, 7, 0i32.to_ne_bytes().to_vec()),
            ],
        );
    }

    #[test]
    fn a_truncated_message_ends_the_batch() {
        let mut buffer = encode(20, 0, 7, &[1, 2, 3, 4]);
        buffer.truncate(18);
        assert_eq!(messages(&buffer).count(), 0);
    }

    #[test]
    fn attributes_round_trip_with_padding_and_flags() {
        let mut nested = Vec::new();
        push_attribute(&mut nested, 1, &[9]);
        let mut buffer = Vec::new();
        push_attribute(&mut buffer, 2 | NLA_F_NESTED, &nested);
        push_attribute(&mut buffer, 3, &[1, 2, 3, 4, 5]);
        assert_eq!(buffer.len() % 4, 0);
        let parsed: Vec<_> = attributes(&buffer)
            .map(|a| (a.kind, a.value.to_vec()))
            .collect();
        assert_eq!(parsed, [(2, nested.clone()), (3, vec![1, 2, 3, 4, 5])]);
        let outer = attribute(&buffer, 2).unwrap();
        assert_eq!(outer.raw.len(), 4 + nested.len());
        assert_eq!(attribute(outer.value, 1).unwrap().value, [9]);
    }
}
