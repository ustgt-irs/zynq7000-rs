//! # CAN module
//!
//! Support for the Zynq-7000 processing-system CAN controllers.

use zynq7000::{
    can::{BASE_ADDR_0, BASE_ADDR_1, MmioRegisters},
    slcr::reset::DualClockReset,
};

use crate::{PeriphSelect, enable_amba_peripheral_clock, slcr::Slcr};

/// Processing-system CAN peripheral ID.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CanId {
    /// CAN controller 0.
    Can0 = 0,
    /// CAN controller 1.
    Can1 = 1,
}

impl CanId {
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

        Self { regs, id }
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
