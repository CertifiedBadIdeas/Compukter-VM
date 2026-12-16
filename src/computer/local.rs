/*
 * The Compukters Developers
 *
 * Copyright 2026 Vsevolod Petrov (lazyhat)
 *
 * Licensed under the Apache License, Version 2.0 (the "License");
 * you may not use this file except in compliance with the License.
 * You may obtain a copy of the License at
 *
 *     https://www.apache.org/licenses/LICENSE-2.0
 *
 * Unless required by applicable law or agreed to in writing, software
 * distributed under the License is distributed on an "AS IS" BASIS,
 * WITHOUT WARRANTIES OR CONDITIONS OF ANY KIND, either express or implied.
 * See the License for the specific language governing permissions and
 * limitations under the License.
 */

use super::*;
use crate::execution::checkpoint::checkpoint_struct;
use std::collections::VecDeque;

// The first four bytes in a delivered message are the VM-authenticated sender PID.
const MAILBOX: usize = 8;
const BYTES: usize = 16384;
const LOG: usize = 2048;
const HISTORY: usize = 16;

#[derive(Debug, Default)]
pub(super) struct LocalRuntime {
    pub(super) active: usize,
    pub(super) supervised: bool,
    next: usize,
    exited: VecDeque<Exit>,
}
#[derive(Debug)]
struct Exit {
    pid: i32,
    status: i32,
    log: Vec<u16>,
}
#[derive(Debug, Default)]
pub(super) struct LocalProcess {
    pub(super) pid: i32,
    parent: i32,
    pub(super) independent: bool,
    pub(super) background: bool,
    pub(super) killed: bool,
    stopping: bool,
    endpoint: String,
    inbox: VecDeque<Vec<u8>>,
    pub(super) receiving: Option<(TaskId, RequestId)>,
    child_event: bool,
    log: Vec<u16>,
}
checkpoint_struct!(LocalRuntime {
    active,
    supervised,
    next,
    exited
});
checkpoint_struct!(Exit { pid, status, log });
checkpoint_struct!(LocalProcess {
    pid,
    parent,
    independent,
    background,
    killed,
    stopping,
    endpoint,
    inbox,
    receiving,
    child_event,
    log
});

fn valid_name(s: &str) -> bool {
    !s.is_empty()
        && s.len() <= 64
        && s.as_bytes()[0].is_ascii_alphanumeric()
        && s.bytes()
            .all(|c| c.is_ascii_alphanumeric() || b"._-".contains(&c))
}

impl LocalRuntime {
    pub(super) fn retained_log_bytes(&self) -> u64 {
        (self.exited.capacity() * std::mem::size_of::<Exit>()
            + self
                .exited
                .iter()
                .map(|e| e.log.capacity() * 2)
                .sum::<usize>()) as u64
    }
}
impl LocalProcess {
    pub(super) fn device_name(&self) -> Option<&str> {
        self.endpoint.strip_prefix("dev.").filter(|s| valid_name(s))
    }

    pub(super) fn root() -> Self {
        Self {
            pid: 1,
            ..Default::default()
        }
    }
    pub(super) fn child(parent: &Self, scope: u64, mode: u32) -> Self {
        let replace = mode == 3;
        Self {
            pid: if replace {
                parent.pid
            } else {
                (scope + 1) as i32
            },
            parent: if replace { parent.parent } else { parent.pid },
            independent: if replace {
                parent.independent
            } else {
                mode >= 4
            },
            background: parent.background || mode == 4,
            stopping: replace && parent.stopping,
            ..Default::default()
        }
    }
    fn append(&mut self, units: &[u16]) {
        let start = units.len().saturating_sub(LOG);
        let excess = (self.log.len() + units.len() - start).saturating_sub(LOG);
        self.log.drain(..excess);
        self.log.extend_from_slice(&units[start..]);
        if self
            .log
            .first()
            .is_some_and(|u| (0xdc00..=0xdfff).contains(u))
        {
            self.log.remove(0);
        }
    }
    pub(super) fn resident(&self) -> u64 {
        (self.inbox.capacity() * std::mem::size_of::<Vec<u8>>()
            + self.inbox.iter().map(Vec::capacity).sum::<usize>()
            + self.log.capacity() * 2
            + self.endpoint.capacity()) as u64
    }
    fn deliver(&mut self, message: Vec<u8>) -> bool {
        if self.inbox.len() >= MAILBOX
            || self.inbox.iter().map(Vec::len).sum::<usize>() + message.len() > BYTES
        {
            return false;
        }
        self.inbox.push_back(message);
        true
    }
}

pub(super) enum Call {
    Pid,
    Status(i32),
    Kill(i32),
    Log(i32),
    Bind(String),
    Lookup(String),
    Send(i32, Vec<u8>),
    Receive(bool),
    Parent,
    Endpoints,
    Processes,
    Terminate(i32),
    Stopping,
}

pub(super) fn decode(request: HostRequestView<'_>) -> Result<Call, ComputerError> {
    use HostValueView::*;
    let args = request.arguments();
    match (request.operation(), args.get(0), args.get(1)) {
        (6, None, _) => Ok(Call::Pid),
        (7, Some(I32(pid)), _) => Ok(Call::Status(pid)),
        (8, Some(I32(pid)), _) => Ok(Call::Kill(pid)),
        (9, Some(I32(pid)), _) => Ok(Call::Log(pid)),
        (10, Some(String(s)), _) => Ok(Call::Bind(std::string::String::from_utf16_lossy(s))),
        (11, Some(String(s)), _) => Ok(Call::Lookup(std::string::String::from_utf16_lossy(s))),
        (12, Some(I32(pid)), Some(ByteArray(bytes))) => {
            let mut message = Vec::with_capacity(bytes.len() + 4);
            message.extend_from_slice(&[0; 4]);
            message.extend_from_slice(bytes);
            Ok(Call::Send(pid, message))
        }
        (13, Some(Bool(block)), _) => Ok(Call::Receive(block)),
        (14, None, _) => Ok(Call::Parent),
        (15, None, _) => Ok(Call::Endpoints),
        (16, None, _) => Ok(Call::Processes),
        (17, Some(I32(pid)), _) => Ok(Call::Terminate(pid)),
        (18, None, _) => Ok(Call::Stopping),
        _ => Err(ComputerError::InvalidProcessRequest),
    }
}

impl ProcessFrame {
    fn local_wake(&mut self) -> Result<(), ComputerError> {
        if let Some((task, id)) = self.local.receiving.take() {
            let message = self.local.inbox.pop_front().unwrap_or_default();
            if message.is_empty() {
                self.local.child_event = false;
            }
            self.session
                .resume_internal_for(
                    task,
                    id,
                    HostResponse::Success(HostValueInput::ByteArray(&message)),
                )
                .map_err(ComputerError::Resume)?;
        }
        Ok(())
    }
}

impl ComputerMachine {
    pub(super) fn foreground(&self) -> usize {
        self.sessions
            .iter()
            .rposition(|p| !p.local.background)
            .unwrap_or(0)
    }
    fn ready_process(&self, index: usize) -> bool {
        let f = &self.sessions[index];
        f.pending_process.is_none()
            && (f.local.killed
                || f.session.has_runnable_work()
                || !self.requests_accounted_for(index)
                || ((f.pending_terminal_event.is_some() || f.pending_stdio_read.is_some())
                    && !self.terminal.input_is_empty()))
    }
    /// Mail has priority over peer exit, so the last reply can still be read.
    /// A vanished scope is handled by the process lifecycle cancellation path.
    #[cfg(feature = "experimental-fleet-scheduler")]
    pub(crate) fn mailbox_event(&self, scope: u64, peer: i32) -> Option<bool> {
        let local = &self.sessions.iter().find(|f| f.scope_id == scope)?.local;
        if !local.inbox.is_empty() {
            Some(true)
        } else if local.stopping
            || (peer != 0 && !self.sessions.iter().any(|f| f.local.pid == peer))
        {
            Some(false)
        } else {
            None
        }
    }

    pub(crate) fn ready_peer(&self) -> bool {
        self.local.supervised
            && (0..self.sessions.len()).any(|i| i != self.local.active && self.ready_process(i))
    }
    pub(super) fn select_process(&mut self) {
        if !self.local.supervised || self.pending_compilation.is_some() {
            return;
        }
        let n = self.sessions.len();
        let next = (0..n)
            .map(|i| (self.local.next + i) % n)
            .find(|&i| self.ready_process(i));
        self.local.active = next.unwrap_or_else(|| self.foreground());
        self.local.next = (self.local.active + 1) % n;
    }
    pub(super) fn local_result(
        &mut self,
        task: TaskId,
        id: RequestId,
        value: HostValueInput<'_>,
    ) -> Result<ComputerAdvanceOutcome, ComputerError> {
        self.active_session_mut()
            .resume_internal_for(task, id, HostResponse::Success(value))
            .map_err(ComputerError::Resume)?;
        Ok(ComputerAdvanceOutcome::SliceExhausted)
    }
    pub(super) fn background_stdio(
        &mut self,
        task: TaskId,
        id: RequestId,
        op: StdioOperation,
    ) -> Result<ComputerAdvanceOutcome, ComputerError> {
        match op {
            StdioOperation::ReadLine => self
                .active_session_mut()
                .resume_internal_for(
                    task,
                    id,
                    HostResponse::Failure(HostFailure::new(
                        HostFailureKind::Unavailable,
                        "background input",
                    )),
                )
                .map_err(ComputerError::Resume)?,
            StdioOperation::Write(s) | StdioOperation::WriteError(s) => {
                self.active_frame_mut().local.append(&s);
                return self.local_result(task, id, HostValueInput::Unit);
            }
        }
        Ok(ComputerAdvanceOutcome::SliceExhausted)
    }
    pub(super) fn complete_independent(
        &mut self,
        mut child: LocalProcess,
        completion: ProcessCompletion,
    ) -> Result<(), ComputerError> {
        let status = completion.status();
        if let ProcessCompletion::Failed { diagnostic, .. } = completion {
            child.append(&diagnostic);
        }
        if self.local.exited.len() == HISTORY {
            self.local.exited.pop_front();
        }
        self.local.exited.push_back(Exit {
            pid: child.pid,
            status,
            log: child.log,
        });
        if let Some(p) = self
            .sessions
            .iter_mut()
            .find(|f| f.local.pid == child.parent)
        {
            p.local.child_event = true;
            p.local_wake()?;
        }
        Ok(())
    }
    pub(super) fn handle_local(
        &mut self,
        task: TaskId,
        id: RequestId,
        call: Call,
    ) -> Result<ComputerAdvanceOutcome, ComputerError> {
        use HostValueInput::{Bool, ByteArray, String as Text, I32};
        let me = self.active_frame().local.pid;
        let lookup = |s: &str| {
            self.sessions
                .iter()
                .find(|p| !s.is_empty() && p.local.endpoint == s)
                .map_or(0, |p| p.local.pid)
        };
        let text;
        let value = match call {
            Call::Pid => I32(me),
            Call::Parent => I32(self.active_frame().local.parent),
            Call::Stopping => Bool(self.active_frame().local.stopping),
            Call::Status(pid) => I32(if self.sessions.iter().any(|f| f.local.pid == pid) {
                -1
            } else {
                self.local
                    .exited
                    .iter()
                    .find(|e| e.pid == pid)
                    .map_or(-2, |e| {
                        if e.status < 0 {
                            256 - e.status
                        } else {
                            e.status
                        }
                    })
            }),
            Call::Kill(pid) | Call::Terminate(pid) => {
                let force = matches!(call, Call::Kill(_));
                let found = self.sessions.iter().position(|f| {
                    f.local.pid == pid && f.local.independent && (f.local.parent == me || me == 1)
                });
                if let Some(index) = found {
                    for p in &mut self.sessions[index..] {
                        if p.local.pid != pid && p.local.independent {
                            break;
                        }
                        p.local.killed |= force;
                        p.local.stopping = true;
                        p.local_wake()?;
                        if p.pending_process.is_none() {
                            break;
                        }
                    }
                }
                Bool(found.is_some())
            }
            Call::Log(pid) => {
                let units = self
                    .sessions
                    .iter()
                    .find(|p| p.local.pid == pid)
                    .map(|p| &p.local.log)
                    .or_else(|| {
                        self.local
                            .exited
                            .iter()
                            .find(|p| p.pid == pid)
                            .map(|p| &p.log)
                    });
                text = units.cloned().unwrap_or_default();
                Text(&text)
            }
            Call::Bind(name) => {
                let ok = name.is_empty()
                    || (valid_name(&name)
                        && (name != "system.init" || me == 1)
                        && (lookup(&name) == 0 || lookup(&name) == me));
                if ok {
                    self.active_frame_mut().local.endpoint = name;
                }
                Bool(ok)
            }
            Call::Lookup(name) => I32(lookup(&name)),
            Call::Send(pid, mut message) => {
                let mut ok = false;
                if (5..=4096).contains(&message.len()) {
                    if let Some(p) = self
                        .sessions
                        .iter_mut()
                        .find(|p| p.local.pid == pid && !p.local.killed)
                    {
                        message[..4].copy_from_slice(&me.to_be_bytes());
                        ok = p.local.deliver(message);
                        if ok {
                            p.local_wake()?;
                        }
                    }
                }
                Bool(ok)
            }
            Call::Receive(block) => {
                let p = &mut self.active_frame_mut().local;
                if let Some(message) = p.inbox.pop_front() {
                    return self.local_result(task, id, ByteArray(&message));
                }
                if block && !p.child_event && !p.stopping && p.receiving.is_none() {
                    p.receiving = Some((task, id));
                    return Ok(ComputerAdvanceOutcome::SliceExhausted);
                }
                p.child_event = false;
                ByteArray(&[])
            }
            Call::Endpoints | Call::Processes => {
                let mut s = String::new();
                for f in &self.sessions {
                    if matches!(call, Call::Processes) {
                        let path = f
                            .executable
                            .as_ref()
                            .map_or_else(|| "/boot/init".to_owned(), |(path, _)| path.to_string());
                        s.push_str(&format!(
                            "{} {} {} {}\n",
                            f.local.pid,
                            f.local.parent,
                            if f.local.background { "bg" } else { "fg" },
                            path
                        ));
                    } else if !f.local.endpoint.is_empty() {
                        s.push_str(&f.local.endpoint);
                        s.push('\n');
                    }
                }
                text = bounded_utf16(&s, self.maximum_text_code_units).into_vec();
                Text(&text)
            }
        };
        self.local_result(task, id, value)
    }
    pub(super) fn local_valid(&self) -> bool {
        let mut names = std::collections::BTreeSet::new();
        let mut pids = std::collections::BTreeSet::new();
        self.local.active < self.sessions.len()
            && self.local.next <= self.process_limits.maximum_depth as usize
            && self.local.exited.len() <= HISTORY
            && (self.local.supervised
                || (self.local.active + 1 == self.sessions.len()
                    && self.sessions.iter().all(|f| !f.local.independent)))
            && self.local.exited.iter().all(|e| {
                e.pid > 1
                    && e.log.len() <= LOG
                    && (-11..=255).contains(&e.status)
                    && pids.insert(e.pid)
            })
            && self.sessions.iter().enumerate().all(|(i, f)| {
                let l = &f.local;
                l.pid > 0
                    && l.pid as u64 <= self.process_starts
                    && pids.insert(l.pid)
                    && (i == 0 || (l.parent > 0 && l.parent < l.pid))
                    && (i == 0 || !self.sessions[i - 1].local.background || l.background)
                    && (!l.independent || l.background || (i == 1 && l.parent == 1))
                    && (i != 0 || (l.pid == 1 && !l.independent && !l.background && !l.killed))
                    && (l.endpoint.is_empty()
                        || (valid_name(&l.endpoint)
                            && names.insert(&l.endpoint)
                            && (l.endpoint != "system.init" || i == 0)))
                    && l.log.len() <= LOG
                    && l.inbox.len() <= MAILBOX
                    && l.inbox.iter().all(|v| {
                        (5..=4096).contains(&v.len()) && {
                            let pid = i32::from_be_bytes([v[0], v[1], v[2], v[3]]);
                            pid > 0 && pid as u64 <= self.process_starts
                        }
                    })
                    && l.inbox.iter().map(Vec::len).sum::<usize>() <= BYTES
                    && (i == 0 || l.independent || self.sessions[i - 1].pending_process.is_some())
                    && (f.pending_process.is_none()
                        || self
                            .sessions
                            .get(i + 1)
                            .is_some_and(|c| !c.local.independent && c.local.parent == l.pid))
                    && (!l.background
                        || (f.pending_stdio_read.is_none() && f.pending_terminal_event.is_none()))
                    && l.receiving.is_none_or(|(task, id)| {
                        l.inbox.is_empty()
                            && f.session.checkpoint_host_request_operation(task, id)
                                == Some((TERMINAL_NAMESPACE, PROCESS_NAME, 4, 13))
                    })
            })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::execution::checkpoint::{Checkpoint, Reader, Writer};
    #[cfg(feature = "experimental-fleet-scheduler")]
    #[test]
    fn mailbox_readiness_is_scoped_and_preserves_a_departed_senders_reply() {
        let mut machine = ComputerMachine::start(
            crate::execution::fixtures::two_block_artifact(1, 1),
            super::super::tests::profile(),
            &[],
            &[],
        )
        .unwrap();
        assert_eq!(machine.mailbox_event(0, 0), None);
        assert_eq!(machine.mailbox_event(0, 1), None);
        assert_eq!(machine.mailbox_event(0, 2), Some(false));
        assert!(machine.sessions[0].local.deliver(vec![0, 0, 0, 2, 42]));
        assert_eq!(machine.mailbox_event(1, 2), None);
        assert_eq!(machine.mailbox_event(0, 2), Some(true));
        assert_eq!(machine.sessions[0].local.inbox.pop_front().unwrap()[4], 42);
        machine.sessions[0].local.stopping = true;
        assert_eq!(machine.mailbox_event(0, 0), Some(false));
    }

    #[test]
    fn inbox_backpressure_is_bounded_and_checkpoint_preserves_fifo() {
        for size in [5, 4096] {
            let mut p = LocalProcess::root();
            p.endpoint = "dev.telemetry".into();
            let count = MAILBOX.min(BYTES / size);
            for n in 0..count {
                assert!(p.deliver(vec![n as u8; size]));
            }
            assert!(!p.deliver(vec![42; size]));
            let mut w = Writer::new(65536);
            p.write(&mut w).unwrap();
            let bytes = w.finish();
            let mut r = Reader::new(&bytes, 65536, 65536).unwrap();
            let mut restored = LocalProcess::read(&mut r).unwrap();
            assert_eq!(Some("telemetry"), restored.device_name());
            for n in 0..count {
                assert_eq!(restored.inbox.pop_front().unwrap(), vec![n as u8; size]);
            }
            assert!(restored.deliver(vec![0; size]));
        }
    }
    #[test]
    fn output_is_bounded_to_the_most_recent_units() {
        let mut p = LocalProcess::root();
        p.append(&vec![1; LOG + 1]);
        p.append(&[2, 3]);
        assert_eq!(p.log.len(), LOG);
        assert_eq!(&p.log[LOG - 2..], &[2, 3]);
    }
}
