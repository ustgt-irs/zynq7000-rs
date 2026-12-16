//! Zynq-7000 PS CAN example.
//!
//! This example exercises the public CAN HAL API added by the CAN support PR:
//! configuration, blocking/async transmission, interrupt-driven reception, and
//! application-owned RX delivery.
//!
//! Hardware execution requires board-specific CAN pin routing and an external
//! CAN transceiver. The raw bit-timing values below must also match the CAN
//! reference clock configured by the FSBL / PS7 initialization.

#![no_std]
#![no_main]

use aarch32_cpu::asm::nop;
use core::panic::PanicInfo;

use embassy_executor::Spawner;
use embassy_sync::{blocking_mutex::raw::CriticalSectionRawMutex, channel::Channel};
use z7_defmt_rtt as _;
use zynq7000_hal::{
    can::{
        BitTimingConfig, Can, CanId, ReceivedFrame, StandardFrame, on_interrupt_rx, on_interrupt_tx,
    },
    generic_interrupt_handler,
};

use zynq7000_rt as _;

/// Frames delivered from the CAN0 interrupt handler to the async application.
///
/// Queue ownership deliberately stays in the example rather than the HAL.
static CAN_RX_CHANNEL: Channel<CriticalSectionRawMutex, ReceivedFrame, 8> = Channel::new();

/// Example Standard CAN identifier.
const CAN_ID: u16 = 0x123;

/// Raw example timing configuration.
///
/// These are valid controller field values, but the resulting bus bitrate
/// depends on the CAN reference clock configured by the platform firmware.
/// They must be adjusted for the target board and CAN bus before hardware use.
const CAN_BIT_TIMING: BitTimingConfig = BitTimingConfig::new(
    4,  // prescaler
    1,  // synchronization jump width
    13, // time segment 1
    2,  // time segment 2
);

/// Entry point which calls the Embassy main method.
#[zynq7000_rt::entry]
fn entry_point() -> ! {
    main();
}

#[embassy_executor::main]
async fn main(_spawner: Spawner) -> ! {
    let periphs =
        zynq7000_hal::init(zynq7000_hal::Config::default()).expect("HAL initialization failed");

    defmt::println!("-- Zynq-7000 PS CAN public API example --");

    let mut can = Can::new(periphs.can_0).expect("CAN0 peripheral expected");

    can.configure_bit_timing(CAN_BIT_TIMING)
        .expect("valid CAN bit timing");

    zynq7000_hal::register_interrupt(CanId::Can0.interrupt_id(), can0_interrupt_handler);

    can.enable_rx_interrupts();
    can.enable();

    let blocking_frame =
        StandardFrame::new(CAN_ID, &[1, 2, 3, 4]).expect("valid Standard CAN frame");

    defmt::info!(
        "enqueue blocking CAN frame: id={:#x}, len={}",
        blocking_frame.id(),
        blocking_frame.len()
    );

    // This demonstrates the blocking public TX API. It returns once the frame
    // has been accepted by the hardware TX FIFO; it does not imply successful
    // transmission on a physical CAN bus.
    can.transmit_blocking(&blocking_frame);

    let async_frame =
        StandardFrame::new(CAN_ID + 1, &[5, 6, 7, 8]).expect("valid Standard CAN frame");

    defmt::info!(
        "enqueue async CAN frame: id={:#x}, len={}",
        async_frame.id(),
        async_frame.len()
    );

    // If the TX FIFO is full, this waits for the CAN TX interrupt helper to
    // wake the task once transmission progress creates FIFO space.
    can.transmit_async(&async_frame).await;

    defmt::info!("async CAN frame accepted by TX FIFO");

    loop {
        let frame = CAN_RX_CHANNEL.receive().await;

        defmt::info!(
            "RX CAN frame: id={:#x}, extended={}, remote={}, len={}, timestamp={}",
            frame.id(),
            frame.is_extended(),
            frame.is_remote(),
            frame.len(),
            frame.timestamp()
        );

        for byte in frame.data() {
            defmt::info!("RX data byte: {:#04x}", byte);
        }
    }
}

/// CAN0 handler registered in the HAL interrupt map.
///
/// TX and RX share the same CAN interrupt, so this handler dispatches both HAL
/// helpers before returning to the generic GIC handler.
///
/// # Safety
///
/// Only registered for the CAN0 interrupt.
unsafe fn can0_interrupt_handler() {
    // SAFETY: This function is registered exclusively for CAN0.
    unsafe {
        on_interrupt_tx(CanId::Can0);

        if let Err(error) = on_interrupt_rx(CanId::Can0, |frame| {
            if CAN_RX_CHANNEL.try_send(frame).is_err() {
                defmt::warn!("CAN RX channel full, dropping frame");
            }
        }) {
            defmt::warn!("CAN RX decode error: {}", defmt::Display2Format(&error));
        }
    }
}

#[zynq7000_rt::irq]
pub fn irq_handler() {
    // SAFETY: Called once from the architecture IRQ entry point.
    let result = unsafe { generic_interrupt_handler() };
    if let Err(error) = result
        && error != zynq7000_hal::Interrupt::Spurious
    {
        panic!("Generic interrupt handler failed handling {:?}", error);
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
fn prefetch_abort_handler() -> ! {
    loop {
        nop();
    }
}

#[panic_handler]
fn panic(info: &PanicInfo) -> ! {
    defmt::error!("panic: {}", defmt::Display2Format(info));
    loop {
        nop();
    }
}
