//! # CAN module
//!
//! Support for the Zynq-7000 processing-system CAN controllers.

use core::task::Poll;

use arbitrary_int::{u2, u3, u4, u11, u18};
use embassy_sync::waitqueue::AtomicWaker;

use zynq7000::{
    can::{
        BASE_ADDR_0, BASE_ADDR_1, BaudRatePrescaler, BitTiming, DataWord1, DataWord2, Dlc,
        EnableBit, InterruptClear, MmioRegisters, ModeSelect, SwReset, TxIdentifier,
    },
    slcr::reset::DualClockReset,
};

use crate::{PeriphSelect, enable_amba_peripheral_clock, slcr::Slcr};

static CAN_TX_WAKERS: [AtomicWaker; 2] = [const { AtomicWaker::new() }; 2];

/// Processing-system CAN peripheral ID.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CanId {
    /// CAN controller 0.
    Can0 = 0,
    /// CAN controller 1.
    Can1 = 1,
}

impl CanId {
    #[inline]
    const fn index(self) -> usize {
        match self {
            Self::Can0 => 0,
            Self::Can1 => 1,
        }
    }

    /// GIC interrupt associated with this CAN controller.
    #[inline]
    pub const fn interrupt_id(&self) -> crate::Interrupt {
        match self {
            CanId::Can0 => crate::Interrupt::Spi(crate::SpiInterrupt::Can0),
            CanId::Can1 => crate::Interrupt::Spi(crate::SpiInterrupt::Can1),
        }
    }

    /// AMBA peripheral-clock selector.
    #[inline]
    pub const fn periph_select(&self) -> PeriphSelect {
        match self {
            CanId::Can0 => PeriphSelect::Can0,
            CanId::Can1 => PeriphSelect::Can1,
        }
    }

    /// Unsafely steal the register block for this CAN controller.
    ///
    /// # Safety
    ///
    /// This circumvents the normal peripheral ownership guarantees. The caller
    /// must ensure that no conflicting CAN register-block instance exists.
    #[inline]
    pub unsafe fn steal_regs(&self) -> MmioRegisters<'static> {
        match self {
            CanId::Can0 => zynq7000::can::Registers::new_mmio_fixed0(),
            CanId::Can1 => zynq7000::can::Registers::new_mmio_fixed1(),
        }
    }
}

/// Common trait for processing-system CAN peripherals.
pub trait PsCan {
    /// Obtain the CAN register block.
    fn reg_block(&self) -> MmioRegisters<'static>;

    /// Determine which processing-system CAN peripheral this register block
    /// represents.
    fn can_id(&self) -> Option<CanId>;
}

impl PsCan for MmioRegisters<'static> {
    #[inline]
    fn reg_block(&self) -> MmioRegisters<'static> {
        // SAFETY: The block is passed into the driver by value. The clone is
        // used to transfer access into the HAL abstraction.
        unsafe { self.clone() }
    }

    #[inline]
    fn can_id(&self) -> Option<CanId> {
        // SAFETY: Only the MMIO base address is inspected. The pointer is not
        // dereferenced here.
        let base_addr = unsafe { self.ptr() } as usize;

        if base_addr == BASE_ADDR_0 {
            Some(CanId::Can0)
        } else if base_addr == BASE_ADDR_1 {
            Some(CanId::Can1)
        } else {
            None
        }
    }
}

/// The supplied register block is not one of the processing-system CAN
/// controllers.
#[derive(Debug, thiserror::Error)]
#[error("register block is not a processing-system CAN peripheral")]
pub struct InvalidPsCanError;

/// Raw CAN bit-timing configuration.
///
/// The values stored here are the actual CAN timing quantities. The Zynq-7000
/// register fields encode each value minus one.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct BitTimingConfig {
    /// Baud-rate prescaler. Valid range: 1..=256.
    pub prescaler: u16,
    /// Synchronization jump width in time quanta. Valid range: 1..=4.
    pub sync_jump_width: u8,
    /// Time segment 1 in time quanta. Valid range: 1..=16.
    pub time_segment_1: u8,
    /// Time segment 2 in time quanta. Valid range: 1..=8.
    pub time_segment_2: u8,
}

impl BitTimingConfig {
    /// Create a raw CAN bit-timing configuration.
    pub const fn new(
        prescaler: u16,
        sync_jump_width: u8,
        time_segment_1: u8,
        time_segment_2: u8,
    ) -> Self {
        Self {
            prescaler,
            sync_jump_width,
            time_segment_1,
            time_segment_2,
        }
    }

    fn validate(self) -> Result<Self, InvalidBitTiming> {
        if !(1..=256).contains(&self.prescaler)
            || !(1..=4).contains(&self.sync_jump_width)
            || !(1..=16).contains(&self.time_segment_1)
            || !(1..=8).contains(&self.time_segment_2)
            || self.sync_jump_width > self.time_segment_2
        {
            return Err(InvalidBitTiming);
        }

        Ok(self)
    }
}

/// Invalid CAN bit-timing configuration.
#[derive(Debug, thiserror::Error)]
#[error("invalid CAN bit timing")]
pub struct InvalidBitTiming;

/// Standard 11-bit CAN data frame.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct StandardFrame {
    id: u16,
    data: [u8; 8],
    len: u8,
}

impl StandardFrame {
    /// Construct a Standard CAN data frame.
    ///
    /// The identifier must fit in the 11-bit Standard CAN identifier field and
    /// the payload may contain at most eight bytes.
    pub fn new(id: u16, data: &[u8]) -> Result<Self, InvalidFrame> {
        if id > 0x07ff || data.len() > 8 {
            return Err(InvalidFrame);
        }

        let mut frame_data = [0u8; 8];
        frame_data[..data.len()].copy_from_slice(data);

        Ok(Self {
            id,
            data: frame_data,
            len: data.len() as u8,
        })
    }

    /// Standard 11-bit identifier.
    #[inline]
    pub const fn id(&self) -> u16 {
        self.id
    }

    /// Payload.
    #[inline]
    pub fn data(&self) -> &[u8] {
        &self.data[..self.len as usize]
    }

    /// Data length code.
    #[inline]
    pub const fn len(&self) -> u8 {
        self.len
    }

    /// Whether the payload is empty.
    #[inline]
    pub const fn is_empty(&self) -> bool {
        self.len == 0
    }
}

/// Frame received from the CAN RX FIFO.
///
/// Both Standard and Extended CAN identifiers are represented. Remote frames
/// retain their identifier and DLC but should not be interpreted as carrying a
/// normal data payload.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ReceivedFrame {
    id: u32,
    extended: bool,
    remote: bool,
    data: [u8; 8],
    len: u8,
    timestamp: u16,
}

impl ReceivedFrame {
    /// CAN identifier.
    ///
    /// Standard identifiers use the lower 11 bits and Extended identifiers use
    /// the lower 29 bits.
    #[inline]
    pub const fn id(&self) -> u32 {
        self.id
    }

    /// Whether this frame uses the 29-bit Extended CAN identifier format.
    #[inline]
    pub const fn is_extended(&self) -> bool {
        self.extended
    }

    /// Whether this is a Remote Transmission Request frame.
    #[inline]
    pub const fn is_remote(&self) -> bool {
        self.remote
    }

    /// Data length code.
    #[inline]
    pub const fn len(&self) -> u8 {
        self.len
    }

    /// Whether the frame contains no data bytes.
    #[inline]
    pub const fn is_empty(&self) -> bool {
        self.len == 0
    }

    /// Valid received data bytes.
    #[inline]
    pub fn data(&self) -> &[u8] {
        &self.data[..self.len as usize]
    }

    /// 16-bit receive timestamp supplied by the CAN controller.
    #[inline]
    pub const fn timestamp(&self) -> u16 {
        self.timestamp
    }
}

/// Error encountered while decoding an RX FIFO entry.
#[derive(Debug, thiserror::Error)]
pub enum ReceiveError {
    /// Classical CAN frames may contain at most eight data bytes.
    #[error("received invalid CAN DLC {0}")]
    InvalidDlc(u8),
}

/// Invalid CAN frame.
#[derive(Debug, thiserror::Error)]
#[error("invalid CAN frame")]
pub struct InvalidFrame;

/// The CAN transmit FIFO currently has no free entry.
#[derive(Debug, thiserror::Error)]
#[error("CAN transmit FIFO is full")]
pub struct TxFifoFull;

/// Processing-system CAN controller.
///
/// This initial abstraction owns the register block and establishes controller
/// identity and clock ownership. CAN protocol configuration and frame
/// transmission are added separately so their review remains independent from
/// the peripheral-ownership layer.
pub struct Can {
    regs: MmioRegisters<'static>,
    id: CanId,
}

impl Can {
    /// Enable the CAN reference clock for this controller.
    ///
    /// This does not change the shared CAN reference-clock divisors or source.
    /// It only enables the selected CAN instance.
    pub fn enable_ref_clock(&mut self) {
        // SAFETY: Only the selected CAN reference-clock enable bit is changed.
        unsafe {
            Slcr::with(|slcr| {
                slcr.clk_ctrl().modify_can_clk_ctrl(|val| match self.id {
                    CanId::Can0 => val.with_clk_0_act(true),
                    CanId::Can1 => val.with_clk_1_act(true),
                });
            });
        }
    }

    /// Put the controller into configuration mode.
    pub fn enter_config_mode(&mut self) {
        self.regs.write_software_reset(
            SwReset::builder()
                .with_enable(EnableBit::Config)
                .with_reset(false)
                .build(),
        );
    }

    /// Configure the CAN controller's raw bit timing.
    ///
    /// The controller is placed in configuration mode before the timing
    /// registers are changed.
    pub fn configure_bit_timing(
        &mut self,
        config: BitTimingConfig,
    ) -> Result<(), InvalidBitTiming> {
        let config = config.validate()?;

        self.enter_config_mode();

        self.regs.write_mode_select(
            ModeSelect::builder()
                .with_snoop(false)
                .with_loopback(false)
                .with_sleep(false)
                .build(),
        );

        self.regs.write_baudrate_prescaler(
            BaudRatePrescaler::builder()
                .with_prescaler((config.prescaler - 1) as u8)
                .build(),
        );

        self.regs.write_bit_timing(
            BitTiming::builder()
                .with_sync_jump_width(u2::new(config.sync_jump_width - 1))
                .with_time_segment_1(u4::new(config.time_segment_1 - 1))
                .with_time_segment_2(u3::new(config.time_segment_2 - 1))
                .build(),
        );

        Ok(())
    }

    /// Enable normal CAN operation.
    pub fn enable(&mut self) {
        self.regs.write_software_reset(
            SwReset::builder()
                .with_enable(EnableBit::NormalLoopBackOrSleep)
                .with_reset(false)
                .build(),
        );
    }

    /// Create a CAN controller from a processing-system CAN register block.
    pub fn new(can: impl PsCan) -> Result<Self, InvalidPsCanError> {
        let id = can.can_id().ok_or(InvalidPsCanError)?;
        Ok(Self::new_generic(id, can.reg_block()))
    }

    /// Create a CAN controller without configuring MIO or EMIO pins.
    ///
    /// This is useful for board-specific pin routing and for future EMIO
    /// support. The AMBA peripheral clock is enabled so the CAN register block
    /// can be accessed.
    pub fn new_generic(id: CanId, regs: MmioRegisters<'static>) -> Self {
        enable_amba_peripheral_clock(id.periph_select());

        let mut can = Self { regs, id };
        can.enable_ref_clock();
        reset(id);
        can
    }

    /// Return whether at least one message is present in the RX FIFO.
    #[inline]
    pub fn rx_pending(&self) -> bool {
        self.regs.read_interrupt_status().rx_fifo_not_empty()
    }

    /// Enable receive-related CAN interrupts.
    ///
    /// Both RX FIFO-not-empty and successful-message-received sources are
    /// enabled. Applications may route the shared CAN interrupt through their
    /// own handler and call [Self::drain_rx_fifo].
    pub fn enable_rx_interrupts(&mut self) {
        self.regs.modify_interrupt_enable(|val| {
            val.with_rx_fifo_not_empty(true).with_message_received(true)
        });
    }

    /// Disable receive-related CAN interrupts.
    pub fn disable_rx_interrupts(&mut self) {
        self.regs.modify_interrupt_enable(|val| {
            val.with_rx_fifo_not_empty(false)
                .with_message_received(false)
        });
    }

    /// Clear the receive interrupt causes serviced by the RX path.
    pub fn clear_rx_interrupts(&mut self) {
        self.regs.write_interrupt_clear(
            InterruptClear::new_with_raw_value(0)
                .with_rx_fifo_not_empty(true)
                .with_message_received(true),
        );
    }

    /// Attempt to read one frame from the RX FIFO.
    ///
    /// All four RX FIFO words are read for every message, as required by the
    /// Zynq-7000 CAN controller.
    pub fn try_receive(&mut self) -> Result<Option<ReceivedFrame>, ReceiveError> {
        if !self.rx_pending() {
            return Ok(None);
        }

        // The hardware requires all four message words to be read for every
        // RX FIFO entry, independent of the DLC.
        let identifier = self.regs.read_rx_fifo_id();
        let dlc = self.regs.read_rx_fifo_dlc();
        let word1 = self.regs.read_rx_fifo_word1();
        let word2 = self.regs.read_rx_fifo_word2();

        let len = dlc.data_length_code().value();
        if len > 8 {
            // The entry has already been consumed at this point because the
            // complete RX FIFO message was read. Report the invalid DLC rather
            // than attempting to interpret invalid payload bytes.
            return Err(ReceiveError::InvalidDlc(len));
        }

        let extended = identifier.extended_frame();

        let id = if extended {
            ((identifier.standard_id().value() as u32) << 18) | identifier.extended_id().value()
        } else {
            identifier.standard_id().value() as u32
        };

        let remote = if extended {
            identifier.remote_transmission_request()
        } else {
            identifier.substitute_remote_request()
        };

        let data = [
            word1.data_byte_0(),
            word1.data_byte_1(),
            word1.data_byte_2(),
            word1.data_byte_3(),
            word2.data_byte_4(),
            word2.data_byte_5(),
            word2.data_byte_6(),
            word2.data_byte_7(),
        ];

        Ok(Some(ReceivedFrame {
            id,
            extended,
            remote,
            data,
            len,
            timestamp: dlc.rx_timestamp(),
        }))
    }

    /// Drain all currently pending RX FIFO messages.
    ///
    /// Frame delivery policy is intentionally left to the caller. The callback
    /// may forward frames to a synchronous queue, Embassy channel, task, or
    /// other application-specific consumer.
    ///
    /// Returns the first decoding error encountered. The corresponding FIFO
    /// entry has still been fully consumed.
    pub fn drain_rx_fifo(
        &mut self,
        mut on_frame: impl FnMut(ReceivedFrame),
    ) -> Result<(), ReceiveError> {
        let mut first_error = None;

        loop {
            match self.try_receive() {
                Ok(Some(frame)) => on_frame(frame),
                Ok(None) => break,
                Err(error) => {
                    // The malformed FIFO entry was already fully consumed by
                    // try_receive(). Keep draining so later valid messages are
                    // not stranded behind it, but preserve the first error for
                    // the caller.
                    if first_error.is_none() {
                        first_error = Some(error);
                    }
                }
            }
        }

        // Clear RX causes only after the FIFO has been drained.
        self.clear_rx_interrupts();

        match first_error {
            Some(error) => Err(error),
            None => Ok(()),
        }
    }

    /// Return whether the transmit FIFO can accept another frame.
    #[inline]
    pub fn tx_ready(&self) -> bool {
        !self.regs.read_status().tx_fifo_full()
    }

    /// Attempt to enqueue one Standard CAN data frame.
    ///
    /// The DLC and payload words are written first. Writing the identifier
    /// register last commits the prepared frame to the TX FIFO.
    pub fn try_transmit(&mut self, frame: &StandardFrame) -> Result<(), TxFifoFull> {
        if !self.tx_ready() {
            return Err(TxFifoFull);
        }

        let data = frame.data;

        self.regs.write_tx_fifo_dlc(
            Dlc::builder()
                .with_data_length_code(u4::new(frame.len))
                .build(),
        );

        self.regs.write_tx_fifo_word1(
            DataWord1::builder()
                .with_data_byte_0(data[0])
                .with_data_byte_1(data[1])
                .with_data_byte_2(data[2])
                .with_data_byte_3(data[3])
                .build(),
        );

        self.regs.write_tx_fifo_word2(
            DataWord2::builder()
                .with_data_byte_4(data[4])
                .with_data_byte_5(data[5])
                .with_data_byte_6(data[6])
                .with_data_byte_7(data[7])
                .build(),
        );

        // The identifier register is intentionally written last. According to
        // the CAN register interface, this enqueues the frame assembled from
        // the previously written DLC and data registers.
        self.regs.write_tx_fifo_id(
            TxIdentifier::builder()
                .with_standard_id(u11::new(frame.id))
                .with_substitute_remote_request(false)
                .with_extended_frame(false)
                .with_extended_id(u18::new(0))
                .with_remote_transmission_request(false)
                .build(),
        );

        Ok(())
    }

    /// Enable the successful-transmission interrupt used to wait for TX FIFO
    /// space.
    fn enable_tx_wait_interrupt(&mut self) {
        self.regs
            .modify_interrupt_enable(|val| val.with_message_transmitted(true));
    }

    /// Disable the successful-transmission interrupt used by asynchronous TX.
    fn disable_tx_wait_interrupt(&mut self) {
        self.regs
            .modify_interrupt_enable(|val| val.with_message_transmitted(false));
    }

    /// Clear a pending successful-transmission interrupt.
    fn clear_tx_wait_interrupt(&mut self) {
        self.regs.write_interrupt_clear(
            InterruptClear::new_with_raw_value(0).with_message_transmitted(true),
        );
    }

    /// Wait asynchronously for TX FIFO space and enqueue one Standard CAN
    /// frame.
    ///
    /// This returns once the frame has been accepted by the TX FIFO. It does
    /// not wait for that frame to finish transmission on the CAN bus.
    ///
    /// When the FIFO is full, the future relies on [on_interrupt_tx] being
    /// called from the interrupt handler for this CAN controller.
    pub async fn transmit_async(&mut self, frame: &StandardFrame) {
        let idx = self.id.index();
        let guard = TxWaitGuard { can: self };

        core::future::poll_fn(|cx| {
            CAN_TX_WAKERS[idx].register(cx.waker());

            if guard.can.try_transmit(frame).is_ok() {
                guard.can.disable_tx_wait_interrupt();
                return Poll::Ready(());
            }

            guard.can.clear_tx_wait_interrupt();
            guard.can.enable_tx_wait_interrupt();

            // Close the race between observing a full FIFO and enabling the
            // interrupt.
            if guard.can.try_transmit(frame).is_ok() {
                guard.can.disable_tx_wait_interrupt();
                Poll::Ready(())
            } else {
                Poll::Pending
            }
        })
        .await;
    }

    /// Block until the TX FIFO accepts the Standard CAN data frame.
    ///
    /// This function has no timeout. If the CAN controller or bus cannot make
    /// transmit progress, it can wait indefinitely.
    pub fn transmit_blocking(&mut self, frame: &StandardFrame) {
        loop {
            match self.try_transmit(frame) {
                Ok(()) => return,
                Err(TxFifoFull) => core::hint::spin_loop(),
            }
        }
    }

    /// CAN controller ID.
    #[inline]
    pub const fn id(&self) -> CanId {
        self.id
    }

    /// Release the owned CAN register block.
    #[inline]
    pub fn release(self) -> MmioRegisters<'static> {
        self.regs
    }
}

/// Disables the async-TX wake interrupt if a transmit future is cancelled.
struct TxWaitGuard<'a> {
    can: &'a mut Can,
}

impl Drop for TxWaitGuard<'_> {
    fn drop(&mut self) {
        self.can.disable_tx_wait_interrupt();
    }
}

/// Handle successful-transmission interrupts used by asynchronous CAN TX.
///
/// This helper only wakes a task waiting for TX FIFO space. Actual frame
/// serialization remains in [Can::try_transmit].
///
/// # Safety
///
/// This must only be called from an interrupt context associated with
/// `peripheral`. The caller must ensure that interrupt-time register access
/// does not race with incompatible access to the same CAN peripheral.
pub unsafe fn on_interrupt_tx(peripheral: CanId) {
    // SAFETY: Upheld by the caller. Construct the register view directly so
    // interrupt handling never resets or reinitializes the controller.
    let regs = unsafe { peripheral.steal_regs() };
    let mut can = Can {
        regs,
        id: peripheral,
    };

    let enabled = can.regs.read_interrupt_enable();
    let status = can.regs.read_interrupt_status();

    if !enabled.message_transmitted() || !status.message_transmitted() {
        return;
    }

    can.disable_tx_wait_interrupt();
    can.clear_tx_wait_interrupt();

    CAN_TX_WAKERS[peripheral.index()].wake();
}

/// Handle receive-related interrupts for one CAN peripheral.
///
/// This helper is intended to be called from the interrupt handler registered
/// for the corresponding CAN bank. Frame delivery remains application-owned;
/// the callback may forward received frames to a queue, channel, task, or
/// other consumer.
///
/// Interrupts unrelated to the RX path are left untouched.
///
/// # Safety
///
/// This must only be called from an interrupt context associated with
/// `peripheral`. The caller must ensure that interrupt-time register access
/// does not race with incompatible access to the same CAN peripheral.
pub unsafe fn on_interrupt_rx(
    peripheral: CanId,
    on_frame: impl FnMut(ReceivedFrame),
) -> Result<(), ReceiveError> {
    // SAFETY: Upheld by the caller. Do not use `Can::new_generic` here because
    // an interrupt handler must not reset or reinitialize the peripheral.
    let regs = unsafe { peripheral.steal_regs() };
    let mut can = Can {
        regs,
        id: peripheral,
    };

    let status = can.regs.read_interrupt_status();

    if !status.rx_fifo_not_empty() && !status.message_received() {
        return Ok(());
    }

    can.drain_rx_fifo(on_frame)
}

/// Reset one CAN controller through the SLCR.
///
/// This affects the selected processing-system CAN peripheral and therefore
/// must not be called while another driver instance is actively using it.
#[inline]
pub fn reset(id: CanId) {
    let assert_reset = match id {
        CanId::Can0 => DualClockReset::builder()
            .with_periph1_cpu1x_rst(false)
            .with_periph0_cpu1x_rst(true)
            .build(),
        CanId::Can1 => DualClockReset::builder()
            .with_periph1_cpu1x_rst(true)
            .with_periph0_cpu1x_rst(false)
            .build(),
    };

    let release_reset = DualClockReset::builder()
        .with_periph1_cpu1x_rst(false)
        .with_periph0_cpu1x_rst(false)
        .build();

    // SAFETY: Only the CAN reset-control register is modified.
    unsafe {
        Slcr::with(|regs| {
            regs.reset_ctrl().write_can(assert_reset);

            // Keep the peripheral in reset for a small number of CPU cycles,
            // following the pattern used by the existing PS peripheral
            // drivers.
            for _ in 0..3 {
                aarch32_cpu::asm::nop();
            }

            regs.reset_ctrl().write_can(release_reset);
        });
    }
}
