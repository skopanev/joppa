//! Write-path timing telemetry. It records each stage of a workspace write and emits one log
//! line when the write takes at least 50 ms.
use std::time::Instant;

const SLOW_MS: u128 = 50;

pub(super) struct WriteSpan {
    started: Instant,
    stage: Instant,
    wait_ms: u128,
    state_ms: u128,
    apply_ms: u128,
    affected_ms: u128,
    project_ms: u128,
    commit_ms: u128,
}

impl WriteSpan {
    pub(super) fn start() -> Self {
        let now = Instant::now();
        Self {
            started: now,
            stage: now,
            wait_ms: 0,
            state_ms: 0,
            apply_ms: 0,
            affected_ms: 0,
            project_ms: 0,
            commit_ms: 0,
        }
    }

    fn tick(&mut self) -> u128 {
        let now = Instant::now();
        let elapsed = now.duration_since(self.stage).as_millis();
        self.stage = now;
        elapsed
    }

    pub(super) fn waited(&mut self) {
        self.wait_ms = self.tick();
    }

    pub(super) fn loaded_state(&mut self) {
        self.state_ms = self.tick();
    }

    pub(super) fn applied(&mut self) {
        self.apply_ms = self.tick();
    }

    pub(super) fn affected(&mut self) {
        self.affected_ms = self.tick();
    }

    pub(super) fn projected(&mut self) {
        self.project_ms = self.tick();
    }

    pub(super) fn committed(&mut self) {
        self.commit_ms = self.tick();
    }

    pub(super) fn finish(&self, workspace: &str, ops: usize, events: usize) {
        let total_ms = self.started.elapsed().as_millis();
        if total_ms >= SLOW_MS {
            eprintln!(
                "joppa: span write workspace={workspace} ops={ops} events={events} wait_ms={} state_ms={} apply_ms={} affected_ms={} project_ms={} commit_ms={} total_ms={total_ms}",
                self.wait_ms,
                self.state_ms,
                self.apply_ms,
                self.affected_ms,
                self.project_ms,
                self.commit_ms,
            );
        }
    }
}
