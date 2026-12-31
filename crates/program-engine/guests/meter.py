"""Start a Wasmi metering region at each eligible dispatch case.

A plain block shares its enclosing region. A loop without a back edge runs
once and starts its own region. Only split at an empty frame stack, so no
instruction in the new loop needs an operand from outside it.
"""
from dataclasses import dataclass
from pathlib import Path
import sys

BLOCK, LOOP, IF, ELSE, END = 2, 3, 4, 5, 11
BR, BR_IF, BR_TABLE, RETURN = 12, 13, 14, 15
EMPTY = 0x40
TYPES = (0x7f, 0x7e, 0x7d, 0x7c, 0x70, 0x6f)


def leb(value):
    result = bytearray()
    while value >= 128:
        result.append((value & 127) | 128)
        value >>= 7
    result.append(value)
    return result


def sized(data):
    return leb(len(data)) + data


class Reader:
    def __init__(self, data):
        self.data = data
        self.pos = 0

    def take(self, size):
        start = self.pos
        self.pos += size
        if self.pos > len(self.data):
            raise ValueError("truncated module")
        return self.data[start:self.pos]

    def byte(self):
        return self.take(1)[0]

    def integer(self):
        value = 0
        for shift in range(0, 70, 7):
            part = self.byte()
            value |= (part & 127) << shift
            if part < 128:
                return value
        raise ValueError("invalid LEB128")

    def value_type(self):
        tag = self.byte()
        if tag not in TYPES:
            raise ValueError("unsupported value type")
        return tag

    def signature(self):
        if self.byte() != 0x60:
            raise ValueError("expected function type")
        params = self.integer()
        for _ in range(params):
            self.value_type()
        results = self.integer()
        if results > 1:
            raise ValueError("multiple results")
        return params, self.value_type() if results else EMPTY

    def finish(self):
        if self.pos != len(self.data):
            raise ValueError("trailing bytes")


def effect(code, op, types, functions):
    """Read immediates and return the net change in operand count."""
    if op in (0x10, 0x11):  # call, call_indirect
        index = code.integer()
        if op == 0x11:
            code.integer()
        params, result = types[functions[index] if op == 0x10 else index]
        return (result != EMPTY) - params - (op == 0x11)
    if op in (0x01, 0xd1):  # nop, ref.is_null
        return 0
    if op == 0x1a:
        return -1
    if op in (0x1b, 0x1c):
        if op == 0x1c:
            if code.integer() != 1:
                raise ValueError("unsupported select")
            code.value_type()
        return -2
    if 0x20 <= op <= 0x26:  # locals, globals and tables
        code.integer()
        return (1, -1, 0, 1, -1, 0, -2)[op - 0x20]
    if 0x28 <= op <= 0x3e:  # loads and stores
        if code.integer() >= 64:
            raise ValueError("unsupported memory operand")
        code.integer()
        return 0 if op <= 0x35 else -2
    if op in (0x3f, 0x40, 0x41, 0x42, 0xd2):
        code.integer()
        return 0 if op == 0x40 else 1
    if op == 0xd0:
        if code.value_type() not in (0x70, 0x6f):
            raise ValueError("unsupported reference")
        return 1
    if op in (0x43, 0x44):
        code.take(4 if op == 0x43 else 8)
        return 1
    if 0x45 <= op <= 0xc4:
        binary = (0x46 <= op <= 0x4f or 0x51 <= op <= 0x66 or
                  0x6a <= op <= 0x78 or 0x7c <= op <= 0x8a or
                  0x92 <= op <= 0x98 or 0xa0 <= op <= 0xa6)
        return -1 if binary else 0
    if op == 0xfc:
        sub = code.integer()
        if sub < 8:  # saturating conversions
            return 0
        if sub <= 17:  # bulk memory and table instructions
            code.integer()
            if sub in (8, 10, 12, 14):
                code.integer()
            return (-3, 0, -3, -3, -3, 0, -3, -1, 1, -3)[sub - 8]
        raise ValueError(f"unsupported opcode 0xfc {sub}")
    raise ValueError(f"unsupported opcode {op:#x}")


@dataclass
class Frame:
    kind: int
    result: int
    label: int  # nesting level in the output, including inserted loops
    operands: int = 0
    dead: bool = False
    loop_type: int = 0

    def close_loop(self, out, result=EMPTY):
        if self.loop_type:
            out[self.loop_type] = result
            out.append(END)
            self.loop_type = 0


def function(body, result, types, functions):
    code = Reader(body)
    for _ in range(code.integer()):
        code.integer()
        code.value_type()
    out = bytearray(body[:code.pos])
    frames = [Frame(0, result, 0)]
    dispatch = False
    while frames:
        start = code.pos
        op = code.byte()
        frame = frames[-1]
        level = frame.label + bool(frame.loop_type)
        if op in (BLOCK, LOOP, IF):
            tag = code.byte()
            if tag != EMPTY and tag not in TYPES:
                raise ValueError("unsupported block signature")
            if op == IF:
                frame.operands -= 1
            frames.append(Frame(op, tag, level + 1))
        elif op in (ELSE, END):
            # The last region in an arm returns the arm's result.
            frame.close_loop(out, frame.result)
            out.append(op)
            if op == ELSE:
                frame.operands = 0
                frame.dead = False
            else:
                frames.pop()
                if frames:
                    parent = frames[-1]
                    parent.operands += frame.result != EMPTY
                    if (frame.kind == BLOCK and not parent.dead and not parent.operands
                            and body[code.pos] not in (ELSE, END)):
                        parent.close_loop(out)
                        out.extend((LOOP, EMPTY))
                        parent.loop_type = len(out) - 1
            continue
        elif op in (BR, BR_IF, BR_TABLE):
            out.append(op)
            count = 1
            if op == BR_TABLE:
                dispatch = True
                count += code.integer()
                out.extend(leb(count - 1))
            for _ in range(count):
                target = frames[-1 - code.integer()]
                out.extend(leb(level - target.label))
            if op == BR_IF:
                frame.operands -= 1
            else:
                frame.dead = True
            continue
        elif op in (0, RETURN):
            frame.dead = True
        else:
            frame.operands += effect(code, op, types, functions)
        out.extend(body[start:code.pos])
    code.finish()
    return out if dispatch else body


def rewrite(module):
    reader = Reader(module)
    out = bytearray(reader.take(8))
    if out != b"\0asm\1\0\0\0":
        raise ValueError("expected WebAssembly version 1")
    types, functions = [], []
    while reader.pos < len(module):
        section = reader.byte()
        data = reader.take(reader.integer())
        payload = Reader(data)
        if section == 1:
            types = [payload.signature() for _ in range(payload.integer())]
        elif section == 2:
            if payload.integer():
                raise ValueError("guest imports are unsupported")
        elif section == 3:
            functions = [payload.integer() for _ in range(payload.integer())]
        elif section == 10:
            if payload.integer() != len(functions):
                raise ValueError("function count mismatch")
            data = leb(len(functions))
            for index in functions:
                body = payload.take(payload.integer())
                data.extend(sized(function(body, types[index][1], types, functions)))
        else:
            out.append(section)
            out.extend(sized(data))
            continue
        payload.finish()
        out.append(section)
        out.extend(sized(data))
    return bytes(out)


if __name__ == "__main__":
    source, target = map(Path, sys.argv[1:])
    target.write_bytes(rewrite(source.read_bytes()))
