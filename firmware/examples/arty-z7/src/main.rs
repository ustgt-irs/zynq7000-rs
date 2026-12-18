#![no_std]
#![no_main]

use aarch32_cpu::asm::nop;
use arty_z7::PS_CLOCK_FREQUENCY;
use core::panic::PanicInfo;
use embassy_executor::Spawner;
use embassy_time::{Duration, Ticker};
use z7_defmt_rtt as _;
use zynq7000_hal::{BootMode, clocks, generic_interrupt_handler, gpio, gtc};

use zynq7000_rt as _;

/// Entry point which calls the embassy main method.
#[zynq7000_rt::entry]
fn entry_point() -> ! {
    main();
}

const EMIO_PIN_LD0: usize = 0;
const EMIO_PIN_LD1: usize = 1;
const EMIO_PIN_LD2: usize = 2;
const EMIO_PIN_LD3: usize = 3;

const EMIO_PIN_LD4_G: usize = 5;

const EMIO_PIN_LD5_G: usize = 8;

#[embassy_executor::main]
async fn main(_spawner: Spawner) -> ! {
    let periphs = zynq7000_hal::init(zynq7000_hal::Config::default()).unwrap();
    // Clock was already initialized by PS7 Init TCL script or FSBL, we just read it.
    let clocks = clocks::Clocks::new_from_regs(PS_CLOCK_FREQUENCY).unwrap();

    let mut gpio_pins = gpio::Pins::new(periphs.gpio, gpio::Config::default());

    // Set up global timer counter and embassy time driver.
    let gtc = gtc::GlobalTimerCounter::new(periphs.gtc, clocks.arm_clocks());
    zynq7000_hal::time_driver_gtc::init(clocks.arm_clocks(), gtc);

    defmt::println!("-- Zynq 7000 Arty-Z7 GPIO blinky example --");

    let boot_mode = BootMode::new_from_regs();
    defmt::info!("Boot mode: {:?}", boot_mode);

    // The asynchronous XADC read waits on the XADC interrupt.

    let mut ticker = Ticker::every(Duration::from_millis(200));

    let mut mio_led = gpio::Output::new_for_mio(gpio_pins.mio.mio7, gpio::PinState::Low);
    // LD0-LD5 are driven by EMIO,
    let mut emio_leds: [gpio::Output; 6] = [
        gpio::Output::new_for_emio(
            gpio_pins.emio.take(EMIO_PIN_LD0).unwrap(),
            gpio::PinState::Low,
        ),
        gpio::Output::new_for_emio(
            gpio_pins.emio.take(EMIO_PIN_LD1).unwrap(),
            gpio::PinState::Low,
        ),
        gpio::Output::new_for_emio(
            gpio_pins.emio.take(EMIO_PIN_LD2).unwrap(),
            gpio::PinState::Low,
        ),
        gpio::Output::new_for_emio(
            gpio_pins.emio.take(EMIO_PIN_LD3).unwrap(),
            gpio::PinState::Low,
        ),
        // LD4 and LD5 are RBG LEDS, use green to match LD0-3
        gpio::Output::new_for_emio(
            gpio_pins.emio.take(EMIO_PIN_LD4_G).unwrap(),
            gpio::PinState::Low,
        ),
        gpio::Output::new_for_emio(
            gpio_pins.emio.take(EMIO_PIN_LD5_G).unwrap(),
            gpio::PinState::Low,
        ),
    ];
    loop {
        mio_led.toggle();

        // Create a wave pattern across LD0-LD5 (EMIO).
        for led in emio_leds.iter_mut() {
            led.toggle();
            ticker.next().await; // Wait for the next ticker for each toggle
        }
        ticker.next().await; // Wait for the next cycle of the ticker
    }
}

#[zynq7000_rt::irq]
pub fn irq_handler() {
    // Safety: Called here once.
    let result = unsafe { generic_interrupt_handler() };
    if let Err(e) = result {
        panic!("Generic interrupt handler failed handling {:?}", e);
    }
}

#[zynq7000_rt::exception(DataAbort)]
fn data_abort_handler(_faulting_addr: usize) -> ! {
    loop {
        nop();
    }
}

#[zynq7000_rt::exception(Undefined)]
fn undefined_handler(_faulting_addr: usize) -> ! {
    loop {
        nop();
    }
}

#[zynq7000_rt::exception(PrefetchAbort)]
fn prefetch_handler(_faulting_addr: usize) -> ! {
    loop {
        nop();
    }
}

/// Panic handler
#[panic_handler]
fn panic(info: &PanicInfo) -> ! {
    defmt::error!("Panic: {}", defmt::Display2Format(info));
    loop {}
}
