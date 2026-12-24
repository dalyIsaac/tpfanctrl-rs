"""Checks that Windows can load the driver image. Standard library only.

Usage: check-driver.py <driver.sys>

On Windows it also checks that this system's kernel exports everything the driver imports.
"""

import os
import struct
import sys


class Image:
    def __init__(self, path):
        with open(path, "rb") as file:
            self.data = file.read()
        self.pe = self.u32(0x3C)
        assert self.data[self.pe : self.pe + 4] == b"PE\0\0", "not a PE file"
        self.machine = self.u16(self.pe + 4)
        self.characteristics = self.u16(self.pe + 22)
        self.optional = self.pe + 24
        table = self.optional + self.u16(self.pe + 20)
        self.sections = [table + 40 * i for i in range(self.u16(self.pe + 6))]

    def u16(self, at):
        return struct.unpack_from("<H", self.data, at)[0]

    def u32(self, at):
        return struct.unpack_from("<I", self.data, at)[0]

    def u64(self, at):
        return struct.unpack_from("<Q", self.data, at)[0]

    def offset(self, rva):
        for s in self.sections:
            start, size = self.u32(s + 12), max(self.u32(s + 8), self.u32(s + 16))
            if start <= rva < start + size:
                return rva - start + self.u32(s + 20)
        raise ValueError(f"RVA {rva:#x} is outside all sections")

    def string(self, rva):
        at = self.offset(rva)
        return self.data[at : self.data.index(b"\0", at)].decode()

    def directory(self, index):
        return self.u32(self.optional + 112 + 8 * index)

    def imports(self):
        result = {}
        entry = self.offset(self.directory(1))
        while self.u32(entry + 12):
            names = []
            thunk = self.offset(self.u32(entry) or self.u32(entry + 16))
            while value := self.u64(thunk):
                names.append(self.string(value + 2))
                thunk += 8
            result[self.string(self.u32(entry + 12))] = names
            entry += 20
        return result

    def exports(self):
        table = self.offset(self.directory(0))
        names = self.offset(self.u32(table + 32))
        return {self.string(self.u32(names + 4 * i)) for i in range(self.u32(table + 24))}

    def computed_checksum(self):
        field = self.optional + 64
        data = self.data[:field] + b"\0\0\0\0" + self.data[field + 4 :]
        data += b"\0" * (len(data) % 2)
        total = sum(struct.unpack(f"<{len(data) // 2}H", data))
        while total >> 16:
            total = (total & 0xFFFF) + (total >> 16)
        return total + len(self.data)


def main(path):
    image = Image(path)
    assert image.machine == 0x8664, "must be x64"
    assert image.u16(image.optional + 68) == 1, "subsystem must be NATIVE"
    assert not image.characteristics & 1, "relocations must not be stripped"
    assert image.u32(image.optional + 32) >= 0x1000, "sections must be page-aligned"
    stored = image.u32(image.optional + 64)
    computed = image.computed_checksum()
    assert stored == computed, f"checksum is {stored:#x}, should be {computed:#x}"
    for section in image.sections:
        flags = image.u32(section + 36)
        name = image.data[section : section + 8].rstrip(b"\0").decode()
        # Memory Integrity (HVCI) refuses such images.
        assert flags & 0xA0000000 != 0xA0000000, f"{name} is writable and executable"

    imports = image.imports()
    assert {name.lower() for name in imports} <= {"ntoskrnl.exe", "hal.dll"}, imports.keys()
    if sys.platform == "win32":
        system = os.path.join(os.environ["SystemRoot"], "System32")
        for library, names in imports.items():
            missing = set(names) - Image(os.path.join(system, library)).exports()
            assert not missing, f"{library} does not export {missing}"
            print(f"{library}: all {len(names)} imports exist on this system")
    print(f"{path}: OK")


main(sys.argv[1])
