use sharc::{Sharc, Stop};
use sharc_isa::target::Cpu;
use sharc_tools::adsp21371::Board;

#[test]
fn boot_spi_respects_host_clock_and_finishes_dma() {
    for hz in [1_000_000, 20_000_000] {
        let mut core = Sharc::new(266_000_000);
        core.set_cpu(Cpu::Adsp2137x);
        let mut board = Board::new(&mut core, 24_576_000);
        board.boot_spi(&mut core, &[0; 1536], hz).unwrap();
        let end = 384 * 32 * sim_core::PS_PER_S / hz;
        assert!(core.side.now() >= end, "{hz} Hz: {} ps", core.side.now());
        assert!(core.side.now() <= end + sim_core::PS_PER_S.div_ceil(core.side.clock.hz));
        assert_eq!(board.chip.peek(0x1002).unwrap() & 0x10, 0);
        // Allow any final receive DMA event to complete.
        let exit = core.run(&mut board, 1000, Some(end + 1_000_000));
        assert!(matches!(exit.reason, Stop::Budget | Stop::Idle));
        assert_eq!(board.chip.peek(0x1082), Some(0));
    }
}

#[test]
fn boot_spi_reports_receive_overrun() {
    let mut core = Sharc::new(266_000_000);
    core.set_cpu(Cpu::Adsp2137x);
    let mut board = Board::new(&mut core, 24_576_000);
    // The zero kernel never drains SPI after boot DMA ends. Fill the FIFO and
    // receive register, then send another word to exercise SPISTAT.ROVF.
    let error = board
        .boot_spi(&mut core, &[0; 1536 + 32], 20_000_000)
        .unwrap_err();
    assert!(error.contains("SPI receive overrun"), "{error}");
    assert!(error.contains("lower --spi-hz"), "{error}");
}
