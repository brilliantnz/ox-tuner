# Disclaimer & safety warning

**Ox Tuner is experimental, early-stage software under active development. It is not production-ready.**

It can read, write and burn tunes on Speeduino-family ECUs: a bench run on a
Speeduino NO2C (firmware 2025.01.7) verified writes and burns, power-cycle
persistence, and recovery from a cable pull during a burn. Other ECU families are
modeled and tested in software only, and must not be assumed safe or complete on
hardware. Public APIs, file formats and behavior may change without notice, and
bugs should be expected.

This software reads from and writes to an engine control unit (ECU) that controls
a combustion engine. Misuse can destroy an engine, damage hardware, injure people,
or make a vehicle illegal to operate.

## What is and is not validated

- **Speeduino**: read, write and burn verified on a bench ECU with the engine off,
  including read-back, CRC persistence across a power cycle, and restore after a
  cable pull during a burn. This is bench evidence only, not running-engine use.
- **rusEFI**: read/write behavior is modeled and covered by simulator and software
  tests; burn and recovery are not validated on hardware.
- **FOME**: signature recognition and definitions are modeled; read, write and burn
  are not validated on hardware.
- **Other platforms**: hardware lifecycle on Windows and Linux has not been tested.

## No warranty

Ox Tuner is licensed under GPL-3.0-or-later and is provided **"as is", without
warranty of any kind**, express or implied, including but not limited to the
warranties of merchantability and fitness for a particular purpose. The authors and
contributors are not liable for any damage to equipment, engines, vehicles, data, or
persons resulting from its use. See [LICENSE](./LICENSE).

## Test in stages — never on a running engine first

1. **Simulator** — no hardware attached.
2. **Bench** — ECU on a desk with a stable power supply, engine not connected.
3. **Engine** — only after the bench tests pass, at your own risk.

Never run an engine while writing or burning a tune unless you have a verified,
recoverable baseline and understand the failure modes.

## Guarantees this project does not make

- A successful write **does not** mean the tune is safe, correct, or suitable for
  your engine, fuel, climate, or legal limits.
- A passing simulator or software test **does not** validate a family on hardware.
- Emissions and road-legality compliance is entirely the user's responsibility.

## Your data

Connecting to an ECU reads and writes calibration data. Keep backups of a known-good
tune before any write, the project provides no recovery guarantee.
