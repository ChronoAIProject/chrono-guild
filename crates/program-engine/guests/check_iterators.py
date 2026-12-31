"""Check the iterator inventory against both versions of the pinned quickjs.c."""
from pathlib import Path
import re
import tarfile


def rows(table):
    for line in table.splitlines():
        if re.match(r"^\| (?:\d+|-) \|", line):
            _, old, new, receiver, pending, _, _ = line.split("|")
            yield (int(old.replace("-", "0")), int(new.replace("-", "0")),
                   receiver.strip().strip("`"), pending.strip())


def require(condition, site):
    if not condition:
        raise SystemExit(f"Review iterator close at {site} in quickjs.c and README.md")


def sites(lines, pattern):
    return [i for i, line in enumerate(lines) for _ in re.finditer(pattern, line)]


def check_calls(original, guest, table):
    before, after = [], []
    for old, new, receiver, pending in rows(table):
        site = f"{old} -> {new}"
        require(pending in ("Yes", "No"), site)
        require((new == 0) == (old in (44393, 44409)), site)
        flag = "TRUE" if pending == "Yes" else "FALSE"
        call = f"JS_IteratorClose(ctx, {receiver}, {flag})"
        expected = call + ";" if flag == "TRUE" else f"if ({call} < 0)"
        if old == 43991:
            expected += " {"
        if old in (43683, 44390):  # concat and flatMap used their own lookup
            require(pending == "No", site)
            require(f"JS_GetProperty(ctx, {receiver}, JS_ATOM_return)" in original[old], site)
        else:
            before.append(old)
            upstream = expected
            if old in (19046, 44469, 54289):
                upstream = f"if ({call})"
            if old in (44393, 44409, 52572, 52670):
                upstream = call + ";"
            require(original[old].strip() == upstream, site)
        if not new:
            continue
        after.append(new)
        require(guest[new].strip() == expected, site)

    # Keep both coordinates of each call. Counting flags would let a call
    # move from the failed step to the exhausted path or vice versa.
    pattern = r"(?<!static int )\bJS_IteratorClose\b"
    require(sites(original, pattern) == before, "upstream calls")
    require(sites(guest, pattern) == after, "guest calls")


def check_bytecode(original, guest, table):
    # A single opcode handles return(value), throw(value) and return().
    # Compare the entire dispatch and the three branches, including the
    # absent-method jumps and both exception checks.
    require(guest[19118:19151] == original[19084:19117], "OP_iterator_call")
    require(guest[27977:28024] == original[27960:28001] +
            ["            emit_op(s, OP_iterator_check_object);"] +
            original[28001:28006], "yield*")
    require(guest[19061:19067] == original[19032:19038], "OP_iterator_check_object")

    # Each row names the instruction or lookup, including the closes that
    # moved out of the common end of the loop.
    expected = [
        (19092, 19126, "sp[-4]", "No"),
        (26648, 26706, "iterator", "No"),
        (27963, 27980, "sp[-4]", "No"),
        (27984, 28001, "sp[-4]", "No"),
        (27996, 28013, "sp[-4]", "No"),
        (28251, 28290, "iterator", "No"),
        (28310, 28250, "iterator", "No"),
        (28327, 28359, "iterator", "No"),
        (28766, 0, "iterator", "No"),
        (0, 28288, "iterator", "No"),
        (0, 28355, "iterator", "No"),
        (0, 28822, "iterator", "Yes"),
    ]
    require(list(rows(table)) == expected, "bytecode table")
    # Include dispatch and stack accounting so that another use of either
    # instruction, even outside emit_op, requires a review.
    for op, before, after in [
        ("OP_iterator_call", [19084, 27963, 27984, 27996], [19118, 27980, 28001, 28013]),
        ("OP_iterator_close", [19039, 26648, 28251, 28327, 28766, 35789],
                              [19073, 26706, 28290, 28359, 35853]),
    ]:
        require(sites(original, rf"\b{op}\b") == before, op)
        require(sites(guest, rf"\b{op}\b") == after, op)

    require(sites(guest, r"emit_async_iterator_close\(s\)") == [28288, 28355, 28822], "async closes")
    require(sites(guest, r"\bJS_ATOM_return\b") == [16671, 19127, 28250, 43495, 54273], "return lookups")
    require(guest[16671:16696] == original[16653:16674] +
            ["        location = saved;"] + original[16674:16677], "JS_IteratorClose")
    require(guest[43495:43505] == original[43503:43513], "Iterator.from")
    require(guest[54272:54283] == original[54278:54289] and
            guest[54284:54295] == original[54290:54301], "async adapter")

    # The async return sequence is shared by jumps, returns and throws.
    # Check its operand, nullish branch, argument count and await order.
    require([line.strip() for line in guest[28285:28288]] == [
        "if (top->async_iterator) {", "emit_op(s, OP_drop); /* catch */",
        "emit_op(s, OP_drop); /* next */",
    ], "async jump")
    require(guest[28352].strip() == "if (top->async_iterator) {" and
            guest[28353:28355] == original[28307:28309] and
            guest[28356:28360] == original[28324:28328], "loop return")
    require([line.strip() for line in guest[28249:28263]] == [
        "emit_op(s, OP_get_field2);", "emit_atom(s, JS_ATOM_return);",
        "emit_op(s, OP_dup);", "emit_op(s, OP_is_undefined_or_null);",
        "absent = emit_goto(s, OP_if_true, -1);", "emit_op(s, OP_call_method);",
        "emit_u16(s, 0);", "emit_op(s, OP_await);", "emit_op(s, OP_iterator_check_object);",
        "end = emit_goto(s, OP_goto, -1);", "emit_label(s, absent);",
        "emit_op(s, OP_drop);", "emit_label(s, end);", "emit_op(s, OP_drop);",
    ], "async return")
    require(guest[19070].strip() == "sp[0] = JS_DupValue(ctx, sp[-(5 + SAVED_SITE)]);",
            "async iterator receiver")
    # Both exits from cleanup must return to the original throw.
    require([line.strip() for line in guest[28816:28828]] == [
        "emit_label(s, label_error);",
        "cleanup = emit_goto(s, OP_gosub, -1);",
        "emit_op(s, OP_throw);",
        "emit_label(s, cleanup);",
        "ignore = emit_goto(s, OP_catch, -1);",
        "emit_op(s, OP_iterator_from_finally);",
        "emit_async_iterator_close(s);",
        "emit_op(s, OP_drop); /* catch offset */",
        "emit_op(s, OP_ret);",
        "emit_label(s, ignore);",
        "emit_op(s, OP_drop); /* close failure */",
        "emit_op(s, OP_ret);",
    ], "async rethrow")


if __name__ == "__main__":
    work = Path("../../../target/guests")
    with tarfile.open(work / "quickjs.tar.xz") as archive:
        name, = (n for n in archive.getnames() if n.endswith("/quickjs.c"))
        upstream = archive.extractfile(name).read().decode()
    # Index both files by one-based line number.
    original = [""] + upstream.splitlines()
    guest = [""] + (work / name).read_text().splitlines()
    calls, bytecode = Path("README.md").read_text().split("### Closing an iterator\n")[1].split("#### Bytecode\n")
    check_calls(original, guest, calls)
    check_bytecode(original, guest, bytecode)
