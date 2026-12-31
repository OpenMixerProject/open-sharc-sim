// ENGMODEL-OWNER-UNIT: FU-TOOLS
//! ADSP-21371 board adapter. The core owns RAM and the external array, so
//! debugging, peripheral DMA and CPU accesses all see the same storage.
use adsp2146x::{
    Adsp2146x, AudioPeer, Config, CoreLink, DmaWidth, ExtKind, ResetKind, IVT_NW_2137X,
};
use sharc::mem::{CoreSide, ExtAccess, ExtTiming, SharcBus, Width};
use sharc::{Sharc, Stop};
use sharc_isa::target::Cpu;
use sim_core::Ps;

/// Board-side connections. Supply an AudioPeer for frame input and capture.
#[derive(Default)]
pub struct Peers {
    pub audio: Option<Box<dyn AudioPeer>>,
}

impl std::fmt::Debug for Peers {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Peers")
            .field("audio", &self.audio.as_ref().map(|_| "AudioPeer"))
            .finish()
    }
}

pub struct Link<'a>(pub &'a mut CoreSide, pub &'a mut Peers);

impl std::fmt::Debug for Link<'_> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Link")
            .field("now", &self.0.now())
            .field("peers", &self.1)
            .finish_non_exhaustive()
    }
}

fn width(w: DmaWidth) -> Width {
    match w {
        DmaWidth::W16 => Width::W16,
        DmaWidth::W32 => Width::W32,
        DmaWidth::W48 => Width::W48,
        DmaWidth::W64 => Width::W64,
    }
}

impl CoreLink for Link<'_> {
    fn now(&self) -> Ps {
        self.0.now()
    }
    fn dma_read(&mut self, addr: u32, w: DmaWidth) -> Option<u64> {
        self.0.dma_read(addr, width(w))
    }
    fn dma_write(&mut self, addr: u32, w: DmaWidth, v: u64) -> bool {
        self.0.dma_write(addr, width(w), v)
    }
    fn irq_line(&mut self, p: u8, level: bool) {
        self.0.irq_line(p, level)
    }
    fn irq_latch(&mut self, p: u8) {
        self.0.irq_latch(p)
    }
    fn irq_pin(&mut self, irq: u8, level: bool) {
        self.0.irq_pin(irq, level)
    }
    fn sysctl(&self) -> u32 {
        self.0.sysctl
    }
    fn clock_changed(&mut self, hz: u64) {
        self.0.clock_changed(hz)
    }
    fn boot_idle(&mut self) {
        self.0.boot_idle()
    }
    fn sperri(&mut self, level: bool) {
        self.0.sperri(level)
    }
    fn flag_pins(&mut self, levels: u16) {
        self.0.flag_pins(levels)
    }
    fn audio_peer(&mut self, _: u8) -> Option<&mut dyn AudioPeer> {
        match self.1.audio.as_mut() {
            Some(peer) => Some(peer.as_mut()),
            None => None,
        }
    }
}

pub struct Board {
    pub chip: Adsp2146x,
    pub peers: Peers,
}

impl std::fmt::Debug for Board {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Board")
            .field("config", &self.chip.config())
            .field("peers", &self.peers)
            .finish_non_exhaustive()
    }
}

impl Board {
    /// Direct program load (no boot DMA). Keep the debugger's initial CCLK
    /// until software changes PMCTL. BOOT_CFG=3 selects no boot (DS table 8).
    pub fn new(core: &mut Sharc, clkin_hz: u64) -> Self {
        assert_eq!(core.cpu(), Cpu::Adsp2137x);
        let mut board = Self {
            chip: Adsp2146x::new(Config {
                clkin_hz,
                boot_cfg: 3,
                ivt_nw: IVT_NW_2137X,
                ..Config::default()
            }),
            peers: Peers::default(),
        };
        let hz = core.side.clock.hz;
        board.chip.reset(
            ResetKind::PowerOn,
            &mut Link(&mut core.side, &mut board.peers),
        );
        core.side.clock_changed(hz);
        board
    }

    /// Feed a binary SPI host stream LSB first, one word per 32 serial clocks
    /// (ADSP-2137x HWR ch. 17). The boot kernel, not the host, interprets tags.
    pub fn boot_spi(&mut self, core: &mut Sharc, bytes: &[u8], hz: u64) -> Result<(), String> {
        if bytes.len() < 0x180 * 4 || !bytes.len().is_multiple_of(4) || hz == 0 {
            return Err(
                "expected a 256-instruction boot kernel and whole SPI words at nonzero frequency"
                    .into(),
            );
        }
        let mut cfg = self.chip.config();
        cfg.boot_cfg = 0;
        self.chip.set_config(cfg);
        core.reset(sharc::ResetKind::Hard);
        let mut link = Link(&mut core.side, &mut self.peers);
        self.chip.reset(ResetKind::PowerOn, &mut link);
        self.chip.spi_set_ds(0, true, &mut link);
        self.chip.spi_set_ds(0, false, &mut link);
        let origin = core.side.now();
        let mut words = Vec::with_capacity(bytes.len() / 4);
        for (i, chunk) in bytes.chunks_exact(4).enumerate() {
            let elapsed = (i as u128 + 1) * 32 * u128::from(sim_core::PS_PER_S) / u128::from(hz);
            let at =
                u64::try_from(u128::from(origin) + elapsed).map_err(|_| "SPI time overflow")?;
            let word = u32::from_le_bytes(chunk.try_into().unwrap());
            words.push((at, word.reverse_bits()));
        }
        // An idle boot core has no event to advance towards until the host frames
        // are scheduled. Queue the whole burst so frames also arrive during stalls.
        self.chip.spi_slave_xfer_block(0, &words, 32);
        for (i, &(at, _)) in words.iter().enumerate() {
            let exit = core.run(self, 1 << 40, Some(at));
            if !matches!(exit.reason, Stop::Budget | Stop::Idle) || core.side.now() < at {
                return Err(format!(
                    "boot word {i}, PC {:#x}: {:?}",
                    core.core.pc, exit.reason
                ));
            }
            self.chip.spi_slave_take_miso(0);
            // SPISTAT.ROVF: the host does not wait for the receive DMA.
            if self.chip.peek(0x1002).is_some_and(|stat| stat & 0x10 != 0) {
                return Err(format!(
                    "SPI receive overrun at word {i}, PC {:#x}; lower --spi-hz",
                    core.core.pc
                ));
            }
        }
        self.chip
            .spi_set_ds(0, true, &mut Link(&mut core.side, &mut self.peers));
        Ok(())
    }
}

impl SharcBus for Board {
    fn iop_read(&mut self, addr: u32, side: &mut CoreSide) -> u32 {
        self.chip.iop_read(addr, &mut Link(side, &mut self.peers))
    }
    fn iop_write(&mut self, addr: u32, v: u32, side: &mut CoreSide) {
        self.chip
            .iop_write(addr, v, &mut Link(side, &mut self.peers))
    }
    fn iop_stall(&mut self, addr: u32, write: bool) -> bool {
        self.chip.iop_stall(addr, write)
    }
    fn read_is_pure(&mut self, addr: u32) -> bool {
        self.chip.read_is_pure(addr)
    }
    fn iop_stable_until(&mut self, addr: u32) -> Option<Ps> {
        self.chip.iop_stable_until(addr)
    }
    fn internal_dma_from(&mut self, now: Ps) -> Option<Ps> {
        self.chip.internal_dma_from(now)
    }
    fn block_conflict(&mut self, addr: u32, at: Ps) -> bool {
        self.chip.core_block_conflict(addr, at)
    }
    fn ext_enabled(&mut self, addr: u32, write: bool, side: &mut CoreSide) -> bool {
        self.chip
            .ext_access(addr, write, &mut Link(side, &mut self.peers))
    }
    fn ext_wait(&mut self, acc: ExtTiming, side: &mut CoreSide) -> Ps {
        let kind = match acc.k {
            ExtAccess::Read => ExtKind::Read,
            ExtAccess::Write => ExtKind::Write,
            ExtAccess::Fetch => ExtKind::Fetch,
        };
        self.chip
            .ext_core_time((acc.addr, kind), acc.at, &mut Link(side, &mut self.peers))
    }
    fn flag_out(&mut self, n: u8, level: Option<bool>, side: &mut CoreSide) {
        self.chip
            .flag_out(n, level, &mut Link(side, &mut self.peers));
    }
    fn next_event(&mut self) -> Option<Ps> {
        self.chip.next_event()
    }
    fn run_until(&mut self, t: Ps, side: &mut CoreSide) {
        self.chip.run_until(t, &mut Link(side, &mut self.peers));
    }
}
