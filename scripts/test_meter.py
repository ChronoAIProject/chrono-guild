"""Exercise the guest build's Wasm transformation with an independent runtime."""
import pathlib
import subprocess
import sys
import unittest

sys.path.insert(0, str(pathlib.Path(__file__).resolve().parents[1] / "crates/program-engine/guests"))
import meter


def section(kind, body):
    return bytes([kind, len(body)]) + body


def module(code, signature="60 01 7f 01 7f", imports=b""):
    body = b"\x00" + bytes.fromhex(code)
    return (
        b"\0asm\1\0\0\0"
        + section(1, b"\1" + bytes.fromhex(signature))
        + imports
        + section(3, b"\1\0")
        + section(7, b"\1\1f\0\0")
        + section(10, bytes([1, len(body)]) + body)
    )


class Meter(unittest.TestCase):
    def test_dispatch(self):
        # The inner block leaves 10 on the enclosing stack. Its end cannot
        # introduce a loop before the drop. Branches to the function carry i32.
        wasm = module("""
            02 40  02 40  02 40
              20 00  0e 02 00 01 02
              1a
            0b
              41 0a  02 40  01  0b  1a
              41 0b  0c 02
            0b
              41 16  20 00  0d 01  1a
            0b
            41 21  0b
        """)
        result = meter.rewrite(wasm)
        self.assertIn(b"\x03\x40", result)
        self.assertEqual(result, meter.rewrite(wasm))
        for binary in (wasm, result):
            values = subprocess.check_output(["node", "-e", """
                const bytes = Buffer.from(process.argv[1], 'hex');
                const {f} = new WebAssembly.Instance(new WebAssembly.Module(bytes)).exports;
                console.log(f(0), f(1), f(2));
            """, binary.hex()])
            self.assertEqual(values, b"11 22 33\n")

    def test_unsupported_forms(self):
        for binary in [
            module("ff 0b"),
            module("fc 12 0b"),
            module("02 00 0b 0b"),
            module("0b", signature="60 00 02 7f 7f"),
            module("41 00 0b", imports=section(2, bytes.fromhex("01 01 6d 01 66 00 00"))),
        ]:
            with self.subTest(binary=binary), self.assertRaises(ValueError):
                meter.rewrite(binary)


if __name__ == "__main__":
    unittest.main()
