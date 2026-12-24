# PawnIO modules

Unmodified, signed modules from
[PawnIO.Modules 0.2.12](https://github.com/namazso/PawnIO.Modules/releases/tag/0.2.12). They run
inside the [PawnIO](https://pawnio.eu) driver and give access to a few fixed ports:

- `LpcThinkpadEC.bin`: the ThinkPad EC interface at 0x1600-0x161F. Only loads on ThinkPads.
- `LpcACPIEC.bin`: the standard ACPI EC ports 0x62 and 0x66.

They must be next to `tpfanctrl.exe`. CI compares them with the official release.

License: LGPL-2.1-or-later, see `COPYING`. The source is in the repository linked above.
