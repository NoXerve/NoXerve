//! Faults: workers crash, restart and drop out of the view.

use noxerve_placement::WorkerId;
use noxerve_replication::register::{Config, RegisterClient, RegisterReplica};

use super::{Bus, Event, PACE, caller_id, server_id};

impl Bus {
    pub(super) fn fault(&mut self) {
        if !self.faulty() {
            for i in 0..self.p.servers {
                if !self.servers[i].up {
                    self.restart(server_id(i));
                }
            }
            for i in 0..self.p.callers {
                if !self.callers[i].up {
                    self.restart(caller_id(i));
                }
            }
            return;
        }
        if self.rng.chance(self.p.crash) {
            let n = (self.p.servers + self.p.callers) as u64;
            let i = self.rng.range(0, n - 1) as usize;
            let id = if i < self.p.servers {
                server_id(i)
            } else {
                caller_id(i - self.p.servers)
            };
            // At most one server down at a time, so a majority stays.
            let down = self.servers.iter().filter(|s| !s.up).count();
            if i >= self.p.servers || down == 0 {
                self.crash(id);
            }
        }
        self.at(PACE, Event::Fault);
    }

    fn crash(&mut self, id: WorkerId) {
        if self.inc_of(id).is_none_or(|(_, up)| !up) {
            return;
        }
        self.report.crashes += 1;
        self.log(format!("crash {id}"));
        if let Some(s) = self.server(id) {
            s.up = false;
            s.tasks.clear();
            s.sent.clear();
            s.loads.clear();
        } else if let Some(c) = self.caller(id) {
            c.up = false;
            c.open.clear();
            c.loads.clear();
        }
        // Every link to it ends: open calls to it are unavailable.
        let mut broken = Vec::new();
        for (i, s) in self.servers.iter().enumerate() {
            for (&call, &(_, to)) in &s.sent {
                if to == id {
                    broken.push((server_id(i), s.inc, call));
                }
            }
        }
        for (i, c) in self.callers.iter().enumerate() {
            for (&call, p) in &c.open {
                if p.to == id {
                    broken.push((caller_id(i), c.inc, call));
                }
            }
        }
        for (to, inc, call) in broken {
            let d = self.delay();
            self.at(d, Event::Broken { to, inc, call });
        }
        let back = self.rng.range(2_000, 30_000);
        self.at(back, Event::Restart(id));
    }

    pub(super) fn restart(&mut self, id: WorkerId) {
        if self.inc_of(id).is_none_or(|(_, up)| up) {
            return;
        }
        let config = Config::majority((0..self.p.servers).map(server_id)).expect("servers");
        let ranking: Vec<WorkerId> = (0..self.p.servers).map(server_id).collect();
        if let Some(s) = self.server(id) {
            s.inc += 1;
            s.up = true;
            let inc = s.inc;
            s.client = RegisterClient::new(id, inc, config, 1).with_ranking(ranking);
            for r in s.replicas.values_mut() {
                *r = RegisterReplica::from_durable(r.durable().clone(), inc);
            }
            s.next_run = 0;
            self.log(format!("restart {id} at {inc}"));
        } else if let Some(c) = self.caller(id) {
            c.inc += 1;
            c.up = true;
            c.next_root = 0;
            let inc = c.inc;
            self.log(format!("restart {id} at {inc}"));
            self.at(0, Event::Start(id, inc));
        }
    }
}
