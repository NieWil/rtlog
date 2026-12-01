//! Cycle benchmark for the NUCLEO-L432KC: the same log calls through rtlog's
//! `no_std` path or through defmt with defmt-rtt, timed with the DWT cycle
//! counter at 80 MHz. The report is CSV on USART2 (PA2, the ST-LINK virtual
//! COM port) at 115200 baud, in the format of the Zephyr benchmark sample
//! (`c/zephyr/samples/benchmark`). Method and results: `docs/stm32-defmt.md`.
//!
//! One logger per build: `--features rtlog`, `rtlog-strip`, `defmt`, or
//! `baseline` (the harness alone). Adding `footprint` keeps only the four log
//! calls both loggers have, so the images compare byte for byte.

#![no_std]
#![no_main]

use core::arch::asm;
use core::ptr::{read_volatile, write_volatile};
// The critical-section implementation defmt-rtt needs (single core: it masks
// interrupts).
use cortex_m as _;
use cortex_m_rt::entry;
use panic_halt as _;

const SAMPLES: usize = 256;
const DRAIN_INTERVAL: usize = 16;
const CORE_HZ: u32 = 80_000_000;
const BAUD: u32 = 115_200;

const FLASH_ACR: *mut u32 = 0x4002_2000 as *mut u32;
const RCC_CR: *mut u32 = 0x4002_1000 as *mut u32;
const RCC_CFGR: *mut u32 = 0x4002_1008 as *mut u32;
const RCC_PLLCFGR: *mut u32 = 0x4002_100C as *mut u32;
const RCC_AHB2ENR: *mut u32 = 0x4002_104C as *mut u32;
const RCC_APB1ENR1: *mut u32 = 0x4002_1058 as *mut u32;
const GPIOA_MODER: *mut u32 = 0x4800_0000 as *mut u32;
const GPIOA_AFRL: *mut u32 = 0x4800_0020 as *mut u32;
const USART2_CR1: *mut u32 = 0x4000_4400 as *mut u32;
const USART2_BRR: *mut u32 = 0x4000_440C as *mut u32;
const USART2_ISR: *mut u32 = 0x4000_441C as *mut u32;
const USART2_TDR: *mut u32 = 0x4000_4428 as *mut u32;
const DEMCR: *mut u32 = 0xE000_EDFC as *mut u32;
const DWT_CTRL: *mut u32 = 0xE000_1000 as *mut u32;
const DWT_CYCCNT: *mut u32 = 0xE000_1004 as *mut u32;

fn rd(reg: *mut u32) -> u32 {
    // SAFETY: every `reg` above is a memory-mapped register of this part.
    unsafe { read_volatile(reg) }
}

fn wr(reg: *mut u32, value: u32) {
    // SAFETY: as in `rd`.
    unsafe { write_volatile(reg, value) }
}

/// Core clock from the 4 MHz MSI (the reset default) through the PLL:
/// 4 MHz / 1 x 40 / 2 = 80 MHz, with the 4 flash wait states that needs.
fn clock_80mhz() {
    wr(FLASH_ACR, (rd(FLASH_ACR) & !0x7) | 4);
    while rd(FLASH_ACR) & 0x7 != 4 {}
    // PLLSRC = MSI, PLLM = /1, PLLN = x40, PLLR = /2, PLLREN.
    wr(RCC_PLLCFGR, 1 | (40 << 8) | (1 << 24));
    wr(RCC_CR, rd(RCC_CR) | (1 << 24)); // PLLON
    while rd(RCC_CR) & (1 << 25) == 0 {} // PLLRDY
    wr(RCC_CFGR, (rd(RCC_CFGR) & !0x3) | 0x3); // SW = PLL
    while (rd(RCC_CFGR) >> 2) & 0x3 != 0x3 {} // SWS = PLL
}

/// USART2 transmit on PA2 (alternate function 7), 8N1.
fn uart_init() {
    wr(RCC_AHB2ENR, rd(RCC_AHB2ENR) | 1); // GPIOAEN
    wr(RCC_APB1ENR1, rd(RCC_APB1ENR1) | (1 << 17)); // USART2EN
    wr(GPIOA_MODER, (rd(GPIOA_MODER) & !(0x3 << 4)) | (0x2 << 4));
    wr(GPIOA_AFRL, (rd(GPIOA_AFRL) & !(0xF << 8)) | (7 << 8));
    wr(USART2_BRR, CORE_HZ / BAUD);
    wr(USART2_CR1, 1 | (1 << 3)); // USART enable, transmitter enable
}

fn put(byte: u8) {
    while rd(USART2_ISR) & (1 << 7) == 0 {} // TXE
    wr(USART2_TDR, u32::from(byte));
}

fn print(text: &str) {
    text.bytes().for_each(put);
}

fn print_u32(mut value: u32) {
    let mut digits = [0u8; 10];
    let mut len = 0;
    loop {
        digits[len] = b'0' + (value % 10) as u8;
        len += 1;
        value /= 10;
        if value == 0 {
            break;
        }
    }
    digits[..len].iter().rev().for_each(|&d| put(d));
}

#[inline(always)]
pub(crate) fn cyccnt() -> u32 {
    rd(DWT_CYCCNT)
}

/// Start the DWT cycle counter; false if this core has none or it stays still.
fn dwt_start() -> bool {
    wr(DEMCR, rd(DEMCR) | (1 << 24)); // TRCENA
    if rd(DWT_CTRL) & (1 << 25) != 0 {
        return false; // NOCYCCNT
    }
    wr(DWT_CYCCNT, 0);
    wr(DWT_CTRL, rd(DWT_CTRL) | 1); // CYCCNTENA
    let first = cyccnt();
    for _ in 0..32 {
        // SAFETY: a no-op instruction.
        unsafe { asm!("nop") };
    }
    cyccnt() != first
}

/// A value the compiler cannot fold into the call site.
#[inline(always)]
#[cfg_attr(feature = "baseline", allow(dead_code))]
pub(crate) fn input() -> u32 {
    static INPUT: u32 = 42;
    // SAFETY: reads an initialised static.
    unsafe { read_volatile(&raw const INPUT) }
}

#[inline(never)]
fn baseline() {
    // SAFETY: a no-op instruction; keeps the call from being removed.
    unsafe { asm!("nop") };
}

/// Cycles of one call with interrupts masked. The wrapper's own cost is the
/// `baseline` row; it is not subtracted from the other rows.
#[inline(never)]
fn measure(operation: fn()) -> u32 {
    // SAFETY: masks and unmasks interrupts around one call; nothing else in
    // this firmware depends on the mask.
    unsafe { asm!("cpsid i") };
    let start = cyccnt();
    operation();
    let elapsed = cyccnt().wrapping_sub(start);
    unsafe { asm!("cpsie i") };
    elapsed
}

/// Time `operation` `SAMPLES` times and print one CSV row. With `full` the
/// ring is filled first and never drained, so every timed call is a drop.
fn run_case(name: &str, operation: fn(), full: bool) -> bool {
    let mut samples = [0u32; SAMPLES];
    logger::drain();
    if full {
        logger::fill();
    } else {
        for _ in 0..DRAIN_INTERVAL {
            operation();
        }
        logger::drain();
    }
    let drops_before = logger::drops();
    for (index, sample) in samples.iter_mut().enumerate() {
        *sample = measure(operation);
        if !full && (index + 1) % DRAIN_INTERVAL == 0 {
            logger::drain();
        }
    }
    let drops = logger::drops().wrapping_sub(drops_before);
    logger::drain();
    samples.sort_unstable();
    print(name);
    for value in [
        samples[0],
        samples[SAMPLES / 2],
        samples[(SAMPLES * 95).div_ceil(100) - 1],
        samples[SAMPLES - 1],
        drops,
    ] {
        put(b',');
        print_u32(value);
    }
    print("\r\n");
    let expected = if full { SAMPLES as u32 } else { 0 };
    if drops != expected {
        print("RTLOG_BENCH_ERROR: unexpected drops in ");
        print(name);
        print("\r\n");
        return false;
    }
    true
}

#[cfg(feature = "baseline")]
mod logger {
    pub const NAME: &str = "baseline";
    pub const RING: u32 = 0;
    pub const CASES: &[(&str, fn())] = &[];
    pub const FULL: Option<fn()> = None;
    pub fn init() {}
    pub fn drain() {}
    pub fn fill() {}
    pub fn drops() -> u32 {
        0
    }
}

#[cfg(feature = "rtlog")]
mod logger {
    use core::mem::MaybeUninit;
    use core::ptr::addr_of_mut;
    use rtlog::{Consumer, Level, Producer, Ring, Transport, FRAME_MAX};

    pub const NAME: &str = "rtlog";
    const SIZE: usize = 1024;
    pub const RING: u32 = SIZE as u32;
    pub const CASES: &[(&str, fn())] = &[
        #[cfg(not(feature = "footprint"))]
        ("runtime_disabled", disabled),
        ("no_args", empty),
        ("one_u32", one_u32),
        ("three_u32", three_u32),
        ("string_7_bytes", string_arg),
        #[cfg(not(feature = "footprint"))]
        ("span_pair", span_pair),
    ];
    pub const FULL: Option<fn()> = if cfg!(feature = "footprint") {
        None
    } else {
        Some(one_u32)
    };

    static LOG: Ring<SIZE> = Ring::new();
    static mut PRODUCER: MaybeUninit<Producer<'static, SIZE>> = MaybeUninit::uninit();
    static mut CONSUMER: MaybeUninit<Consumer<'static, SIZE>> = MaybeUninit::uninit();

    /// The drain's transport: frames leave the ring and go nowhere, as in the
    /// Zephyr sample. Sending them is not what is timed.
    struct Discard;
    impl Transport for Discard {
        fn write(&mut self, frame: &[u8]) -> Result<(), rtlog::Full> {
            core::hint::black_box(frame);
            Ok(())
        }
    }

    fn clock() -> u64 {
        u64::from(super::cyccnt())
    }

    #[inline(always)]
    fn producer() -> &'static mut Producer<'static, SIZE> {
        // SAFETY: written once in `init` before any use; this firmware has one
        // thread and logs from no interrupt.
        unsafe { (*addr_of_mut!(PRODUCER)).assume_init_mut() }
    }

    pub fn init() {
        rtlog::set_clock(clock, super::CORE_HZ);
        rtlog::set_level(Level::Info);
        if let Some((producer, consumer)) = LOG.split(1) {
            // SAFETY: the only writes, before any read.
            unsafe {
                (*addr_of_mut!(PRODUCER)).write(producer);
                (*addr_of_mut!(CONSUMER)).write(consumer);
            }
        }
    }

    pub fn drain() {
        let mut scratch = [0u8; FRAME_MAX];
        // SAFETY: as in `producer`.
        let consumer = unsafe { (*addr_of_mut!(CONSUMER)).assume_init_mut() };
        // Counted drops are read by `drops` before each drain; the drain
        // would report and clear them.
        rtlog::drain::drain_ring(consumer, &mut Discard, &mut scratch);
    }

    /// Log until the ring refuses a record, then forget the drops so far.
    pub fn fill() {
        while LOG.drops() == 0 {
            one_u32();
        }
        LOG.take_drops();
    }

    pub fn drops() -> u32 {
        LOG.drops()
    }

    #[cfg(not(feature = "footprint"))]
    #[inline(never)]
    fn disabled() {
        rtlog::debug!(to: producer(), "disabled={}", super::input());
    }

    #[inline(never)]
    fn empty() {
        rtlog::info!(to: producer(), "tick");
    }

    #[inline(never)]
    fn one_u32() {
        rtlog::info!(to: producer(), "value={}", super::input());
    }

    #[inline(never)]
    fn three_u32() {
        rtlog::info!(to: producer(), "values={} {} {}", super::input(), super::input(), super::input());
    }

    #[inline(never)]
    fn string_arg() {
        rtlog::info!(to: producer(), "state={}", core::hint::black_box("running"));
    }

    #[cfg(not(feature = "footprint"))]
    #[inline(never)]
    fn span_pair() {
        let span = rtlog::span!(to: producer(), "work");
        producer().span_exit(span);
    }
}

#[cfg(feature = "defmt")]
mod logger {
    use defmt_rtt as _;

    pub const NAME: &str = "defmt";
    /// defmt-rtt's default up-channel buffer, in bytes.
    pub const RING: u32 = 1024;
    // defmt has no runtime level filter and no spans, so those rows are absent.
    pub const CASES: &[(&str, fn())] = &[
        ("no_args", empty),
        ("one_u32", one_u32),
        ("three_u32", three_u32),
        ("string_7_bytes", string_arg),
    ];
    pub const FULL: Option<fn()> = None;

    // Same time source as the rtlog build: one read of the cycle counter.
    defmt::timestamp!("{=u32}", super::cyccnt());

    pub fn init() {}
    /// Nothing to drain: with no debug probe reading it, defmt-rtt overwrites
    /// its buffer and never refuses a frame.
    pub fn drain() {}
    pub fn fill() {}
    pub fn drops() -> u32 {
        0
    }

    #[inline(never)]
    fn empty() {
        defmt::info!("tick");
    }

    #[inline(never)]
    fn one_u32() {
        defmt::info!("value={=u32}", super::input());
    }

    #[inline(never)]
    fn three_u32() {
        defmt::info!(
            "values={=u32} {=u32} {=u32}",
            super::input(),
            super::input(),
            super::input()
        );
    }

    #[inline(never)]
    fn string_arg() {
        defmt::info!("state={=str}", core::hint::black_box("running"));
    }
}

#[entry]
fn main() -> ! {
    clock_80mhz();
    uart_init();
    if dwt_start() {
        // Two seconds, so a serial capture started at reset misses nothing.
        while cyccnt() < 2 * CORE_HZ {}
        report();
    } else {
        print("RTLOG_BENCH_ERROR: DWT CYCCNT unavailable\r\n");
    }
    loop {
        // SAFETY: sleeps until an interrupt; none is enabled.
        unsafe { asm!("wfi") };
    }
}

fn report() {
    logger::init();
    print("RTLOG_BENCH logger=");
    print(logger::NAME);
    for (label, value) in [
        (" core_hz=", CORE_HZ),
        (" timestamp_hz=", CORE_HZ),
        (" samples=", SAMPLES as u32),
        (" ring=", logger::RING),
    ] {
        print(label);
        print_u32(value);
    }
    print("\r\ncase,min_cycles,median_cycles,p95_cycles,max_cycles,drops\r\n");
    let mut ok = run_case("baseline", baseline, false);
    for &(name, operation) in logger::CASES {
        ok = ok && run_case(name, operation, false);
    }
    if let Some(operation) = logger::FULL {
        ok = ok && run_case("full_ring_one_u32", operation, true);
    }
    if ok {
        print("RTLOG_BENCH_DONE\r\n");
    }
}
