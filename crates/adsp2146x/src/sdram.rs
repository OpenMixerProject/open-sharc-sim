// ENGMODEL-OWNER-UNIT: FU-ADSP2146X
//! ADSP-21489 SDR SDRAM controller. Public source: ADSP-214xx HWR rev 1.1,
//! 4-31..4-43, 4-157..4-158, tables A-13..A-15 and appendix B.
//! Storage remains board-owned, just as with DDR2. Timing is command-level, not pin-level.

use crate::regs::{Blk, KEEP_RUN, RO, STUB};
use crate::{Adsp2146x, CoreLink, Ev, ResetKind};
use sim_core::{Ps, PS_PER_S};

const CTL: usize = 0;
const RRC: usize = 1;
const STAT: usize = 2;
const SDPSS: u32 = 1 << 14;
const SDSRF: u32 = 1 << 15;
const DISABLE: u32 = 1 << 2;
const ACTIVE: u32 = 1 << 2;
const RESET: u32 = 1 << 3;
const SELF_REFRESH: u32 = 1 << 1;

#[derive(Clone, Default)]
#[cfg_attr(feature = "snapshot", derive(serde::Serialize, serde::Deserialize))]
pub(crate) struct SdramState {
    reg: [usize; 4],
    done_at: Option<Ps>,
}

impl Adsp2146x {
    pub(crate) fn sdram_init(&mut self) {
        // Appendix B reset values. SDCTL bit 3 is reserved but resets high.
        for (id, addr, name, rst, mask, flags) in [
            (CTL, 0x1800, "SDCTL", 0x0102_000A, 0xFFFF_FFF7, KEEP_RUN),
            (RRC, 0x1802, "SDRRC", 0x0003_081A, 0x001F_0FFF, KEEP_RUN),
            (STAT, 0x1803, "SDSTAT0", RESET, 0, KEEP_RUN | RO),
            (3, 0x1843, "SDSTAT1", 0, 0, KEEP_RUN | RO | STUB),
        ] {
            self.sdram.reg[id] = self.r.add(
                (addr, name),
                (rst, mask, 0, flags),
                (Blk::Sdram, id as u16, 0),
            );
        }
    }

    fn sd(&self, id: usize) -> u32 {
        self.r.v(self.sdram.reg[id])
    }

    fn sd_set(&mut self, id: usize, value: u32) {
        self.r.set(self.sdram.reg[id], value);
    }

    pub(crate) fn sdram_write(&mut self, i: usize, v: u32, _: &mut dyn CoreLink) -> bool {
        if self.r.regs[i].id as usize != CTL {
            return false;
        }
        // RW1S: writing zero does not cancel an armed or running initialization.
        let pending = self.sd(CTL) & SDPSS;
        self.r.store(i, v | pending);
        if v & SDPSS != 0 {
            self.sd_set(STAT, self.sd(STAT) | ACTIVE);
        }
        if v & SDSRF != 0 {
            self.unimpl("SDRAM self-refresh entry/exit is not modelled");
        }
        // HWR A-35: these commands cannot silently behave as ordinary storage.
        if v & (7 << 20) != 0 {
            self.unimpl("SDRAM forced refresh/precharge/load-mode commands are not modelled");
        }
        true
    }

    /// True only after the access-triggered power-up sequence has completed.
    pub fn sdram_ready(&self) -> bool {
        self.is_21489
            && self.sd(STAT) & (RESET | ACTIVE | SELF_REFRESH) == 0
            && self.sd(CTL) & (DISABLE | SDSRF) == 0
    }

    pub(crate) fn sdram_access(&mut self) -> bool {
        let ctl = self.sd(CTL);
        if ctl & DISABLE != 0 {
            self.unimpl("SDRAM access with DSDCTL set: no external access (HWR A-33)");
            return false;
        }
        if ctl & SDPSS != 0 && self.sdram.done_at.is_none() {
            if ctl & (1 << 16) == 0 || ctl & 3 < 2 || (ctl >> 4) & 15 == 0 || (ctl >> 24) & 7 == 0 {
                self.unimpl(
                    "SDRAM initialization with reserved width/CAS/timing fields (HWR A-33..A-35)",
                );
                return false;
            }
            // HWR A-33: precharge, eight auto-refreshes and load-mode (SDPM changes
            // their order, not their total duration). tRFC=tRAS+tRP, tMRD=2 (4-42).
            let tras = ((ctl >> 4) & 15).max(1) as u64;
            let trp = sdram_trp(ctl);
            let clocks = trp + 8 * (tras + trp) + 2;
            let dt = (clocks as u128 * PS_PER_S as u128 / self.ep_clk_hz().max(1) as u128) as Ps;
            let at = self.now + dt.max(1);
            self.sdram.done_at = Some(at);
            self.sched.at(at, Ev::SdramInit);
            self.sd_set(STAT, (self.sd(STAT) | ACTIVE | 1) & !RESET);
            // This is the dummy access required by HWR 4-158, not an early data access.
            return true;
        }
        if !self.sdram_ready() {
            self.unimpl("SDRAM data access before initialization completed (HWR 4-158)");
            return false;
        }
        true
    }

    pub(crate) fn sdram_init_done(&mut self) {
        self.sd_set(CTL, self.sd(CTL) & !SDPSS);
        self.sd_set(STAT, self.sd(STAT) & !(RESET | ACTIVE | 1));
        self.sdram.done_at = None;
    }

    // HWR 4-43: running reset keeps the controller alive. The global scheduler is
    // rebuilt on reset, so reinsert an in-flight initialization at its original deadline.
    pub(crate) fn sdram_reset(&mut self, kind: ResetKind) {
        if !self.is_21489 {
            return;
        }
        if kind == ResetKind::Running {
            if let Some(at) = self.sdram.done_at {
                self.sched.at(at.max(self.now), Ev::SdramInit);
            }
        } else {
            self.sdram.done_at = None;
        }
    }

    /// Conservative single-access command cost (no row-hit or refresh optimization yet).
    /// HWR 4-41..4-42: precharge + activate + CAS + two 16-bit transfers.
    pub(crate) fn sdram_word_ps(&self) -> Ps {
        let c = self.sd(CTL);
        let clocks = sdram_trp(c) + (((c >> 24) & 7).max(1) + (c & 3) + 2) as u64;
        (clocks as u128 * PS_PER_S as u128 / self.ep_clk_hz().max(1) as u128) as Ps
    }
}

// HWR A-33: the three-bit tRP field represents 1..8 clocks, zero means eight.
fn sdram_trp(ctl: u32) -> u64 {
    let n = (ctl >> 8) & 7;
    if n == 0 {
        8
    } else {
        n as u64
    }
}
