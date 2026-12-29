// ENGMODEL-OWNER-UNIT: FU-SHARC
//! The ADSP-2137x: the ADSP-2146x core with its vector table at another address.
mod common;
use common::*;
use sharc::regs::sysctl::IIVT;
use sharc::Ureg;
use sharc_isa::target::Cpu;

// TRLC-LINKS: REQ-SIM-002, REQ-SIM-008
#[test]
fn runs_as_the_2146x_core_with_its_own_vector_table() {
    let mut s = machine(&[li(Ureg::r(1), 7), nop(), nop()]);
    s.core.sysctl |= IIVT;
    assert_eq!((s.cpu(), s.core.ivt_base()), (Cpu::Adsp2146x, 0x8_C000));
    s.set_cpu(Cpu::Adsp2137x);
    assert_eq!((s.cpu(), s.core.ivt_base()), (Cpu::Adsp2137x, 0x9_0000));
    run_to(&mut s, CODE + 2, 100);
    assert_eq!(fx(&s, 1), 7);
    s.reset(sharc::ResetKind::Hard);
    assert_eq!(s.cpu(), Cpu::Adsp2137x);
    // The processor is not part of a saved state.
    let mut plain = machine(&[nop()]);
    plain.restore(&s.snapshot());
    assert_eq!(plain.cpu(), Cpu::Adsp2146x);
    s.restore(&plain.snapshot());
    assert_eq!(s.cpu(), Cpu::Adsp2137x);
    s.set_cpu(Cpu::Adsp2146x);
    s.core.sysctl |= IIVT;
    assert_eq!(s.core.ivt_base(), 0x8_C000);
}
