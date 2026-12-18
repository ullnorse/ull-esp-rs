//! Project-agnostic dual-operator 2-pin MCPWM initializer and lock-free
//! hardware emergency output cutoff (`esp32` and `esp32s3`).
//!
//! Pairs directly with H-bridge drivers expecting
//! `embedded_hal::pwm::SetDutyCycle` (such as `ull_l298n::Channel`), and
//! provides [`force_mcpwm0_outputs_low`] for
//! [`crate::restart::set_emergency_shutdown`].

use esp_hal::gpio::interconnect::PeripheralOutput;
use esp_hal::mcpwm::operator::PwmPinConfig;
use esp_hal::mcpwm::timer::PwmWorkingMode;
use esp_hal::mcpwm::{McPwm, PeripheralClockConfig};
use esp_hal::peripherals::{MCPWM0, SYSTEM};

pub use esp_hal::mcpwm::operator::PwmPin;
pub use esp_hal::mcpwm::timer::Timer;
pub use esp_hal::mcpwm::{FrequencyError, PwmPeripheral};
pub use esp_hal::time::Rate;

/// Clock, carrier frequency, and resolution settings for [`DualPwm`] /
/// [`init_dual_pwm`].
#[derive(Debug, Copy, Clone, Eq, PartialEq)]
pub struct DualPwmConfig {
    /// Prescaled MCPWM peripheral clock (defaults to `40 MHz`).
    pub peripheral_clock: Rate,
    /// PWM output carrier frequency.
    pub frequency: Rate,
    /// Timer top count in count-up mode (`0..=period`, giving `period + 1`
    /// steps and `max_duty_cycle() == period`).
    pub period: u16,
}

impl DualPwmConfig {
    pub const DEFAULT_PERIPHERAL_CLOCK: Rate = Rate::from_mhz(40);

    pub const fn new(frequency: Rate, period: u16) -> Self {
        Self {
            peripheral_clock: Self::DEFAULT_PERIPHERAL_CLOCK,
            frequency,
            period,
        }
    }

    #[must_use]
    pub const fn with_peripheral_clock(mut self, peripheral_clock: Rate) -> Self {
        self.peripheral_clock = peripheral_clock;
        self
    }
}

/// Two 2-pin PWM operator pairs (`operator0` and `operator1`) driven by
/// `timer0` of an MCPWM peripheral (`MCPWM0` by default).
///
/// All four pins start LOW (`0` duty) and implement
/// `embedded_hal::pwm::SetDutyCycle` (`Error = Infallible`). Keep [`Self::timer`]
/// alive for as long as PWM output is needed: `esp-hal` releases the MCPWM
/// function clock when the last timer/operator guard drops.
pub struct DualPwm<'d, PWM = MCPWM0<'d>> {
    pub op0: (PwmPin<'d, PWM, 0, true>, PwmPin<'d, PWM, 0, false>),
    pub op1: (PwmPin<'d, PWM, 1, true>, PwmPin<'d, PWM, 1, false>),
    pub timer: Timer<0, PWM>,
}

impl<'d, PWM: PwmPeripheral + 'd> DualPwm<'d, PWM> {
    /// Initializes `timer0`, `operator0` (`(op0_a, op0_b)`), and `operator1`
    /// (`(op1_a, op1_b)`) in active-high count-up mode with all four outputs
    /// starting LOW.
    pub fn new(
        mcpwm: PWM,
        config: DualPwmConfig,
        op0_a: impl PeripheralOutput<'d>,
        op0_b: impl PeripheralOutput<'d>,
        op1_a: impl PeripheralOutput<'d>,
        op1_b: impl PeripheralOutput<'d>,
    ) -> Result<Self, FrequencyError> {
        const PIN_A: PwmPinConfig<true> = PwmPinConfig::UP_ACTIVE_HIGH;
        const PIN_B: PwmPinConfig<false> = PwmPinConfig::UP_ACTIVE_HIGH;

        let clock = PeripheralClockConfig::with_frequency(config.peripheral_clock)?;
        let timer_clock = clock.timer_clock_with_frequency(
            config.period,
            PwmWorkingMode::Increase,
            config.frequency,
        )?;
        let McPwm {
            timer0: mut timer,
            operator0: mut op0,
            operator1: mut op1,
            ..
        } = McPwm::new(mcpwm, clock);
        op0.set_timer(&timer);
        op1.set_timer(&timer);

        let (mut pin0_a, mut pin0_b) = op0.with_pins(op0_a, PIN_A, op0_b, PIN_B);
        let (mut pin1_a, mut pin1_b) = op1.with_pins(op1_a, PIN_A, op1_b, PIN_B);
        pin0_a.set_timestamp(0);
        pin0_b.set_timestamp(0);
        pin1_a.set_timestamp(0);
        pin1_b.set_timestamp(0);

        timer.start(timer_clock);
        Ok(Self {
            op0: (pin0_a, pin0_b),
            op1: (pin1_a, pin1_b),
            timer,
        })
    }
}

/// Convenience wrapper for [`DualPwm::new`].
pub fn init_dual_pwm<'d, PWM: PwmPeripheral + 'd>(
    mcpwm: PWM,
    config: DualPwmConfig,
    op0_a: impl PeripheralOutput<'d>,
    op0_b: impl PeripheralOutput<'d>,
    op1_a: impl PeripheralOutput<'d>,
    op1_b: impl PeripheralOutput<'d>,
) -> Result<DualPwm<'d, PWM>, FrequencyError> {
    DualPwm::new(mcpwm, config, op0_a, op0_b, op1_a, op1_b)
}

/// Immediately and continuously forces `MCPWM0` operator 0 and operator 1 A/B
/// outputs (`PWM0_0A`, `PWM0_0B`, `PWM0_1A`, `PWM0_1B`) LOW in hardware via
/// `MCPWM_GEN0_FORCE_REG` / `MCPWM_GEN1_FORCE_REG`.
///
/// Lock-free, interrupt-safe, and dual-core panic-hook-safe: safe to register
/// directly with [`crate::restart::set_emergency_shutdown`]. If `MCPWM0`'s
/// peripheral clock has not been enabled yet, returns immediately without
/// touching `MCPWM0` registers.
#[allow(unsafe_code)]
pub fn force_mcpwm0_outputs_low() {
    if !mcpwm0_clock_enabled() {
        return;
    }
    let mcpwm = MCPWM0::regs();
    for op in [0, 1] {
        let force = mcpwm.ch(op).gen_force();
        let prev = force.read();
        let next_a_toggle = !prev.a_nciforce().bit();
        let next_b_toggle = !prev.b_nciforce().bit();
        // SAFETY:
        // - `cntuforce_upmethod = 0` clears the default `0x20` (update-disabled)
        //   reset value so the continuous software force latches immediately.
        // - `a_cntuforce_mode = 1` and `b_cntuforce_mode = 1` hold PWMxA and
        //   PWMxB continuously LOW across all timer events.
        // - `a_nciforce_mode = 1` / `b_nciforce_mode = 1` with toggled
        //   `a_nciforce` / `b_nciforce` also fire an immediate asynchronous
        //   one-shot LOW force in case `PWM_clk` was stopped.
        force.write(|w| unsafe {
            w.cntuforce_upmethod()
                .bits(0)
                .a_cntuforce_mode()
                .bits(1)
                .b_cntuforce_mode()
                .bits(1)
                .a_nciforce_mode()
                .bits(1)
                .a_nciforce()
                .bit(next_a_toggle)
                .b_nciforce_mode()
                .bits(1)
                .b_nciforce()
                .bit(next_b_toggle)
        });
    }
}

#[cfg(feature = "esp32")]
fn mcpwm0_clock_enabled() -> bool {
    let sys = SYSTEM::regs();
    sys.perip_clk_en().read().pwm0_clk_en().bit_is_set()
        && !sys.perip_rst_en().read().pwm0_rst().bit_is_set()
}

#[cfg(feature = "esp32s3")]
fn mcpwm0_clock_enabled() -> bool {
    let sys = SYSTEM::regs();
    sys.perip_clk_en0().read().pwm0_clk_en().bit_is_set()
        && !sys.perip_rst_en0().read().pwm0_rst().bit_is_set()
}
