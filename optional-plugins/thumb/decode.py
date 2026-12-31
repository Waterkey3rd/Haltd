"""One bounded Thumb window. No ELF, session token or probe handle."""
import json
import os
import re
import subprocess
import sys
import tempfile

q = json.load(sys.stdin)
if (q["contract"], q["arch"], q["isa"], q["endian"]) != (
    "disassembly.v1", "arm-cortex-m", "thumb", "little"
):
    raise ValueError("unsupported code context")
base = int(q["base"], 16)
code = bytes.fromhex(q["bytesHex"])
with tempfile.TemporaryDirectory() as directory:
    path = os.path.join(directory, "code.bin")
    with open(path, "wb") as file:
        file.write(code)
    output = subprocess.check_output(
        ["arm-none-eabi-objdump", "-D", "-z", "-b", "binary", "-marm",
         "-Mforce-thumb", "--adjust-vma=" + hex(base), path],
        timeout=1, text=True, env=dict(os.environ, LC_ALL="C")
    )
rows = []
for line in output.splitlines():
    match = re.fullmatch(r"\s*([0-9a-f]+):\s*([0-9a-f]{4}(?: [0-9a-f]{4})?)\s*\t(.+)", line)
    if match:
        address, raw, text = match.groups()
        op = text.split(None, 1)
        rows.append(dict(offset=int(address, 16)-base, size=4 if " " in raw else 2,
                         mnemonic=op[0], operands=" ".join(op[1:]).expandtabs(1)))
print(json.dumps(dict(contract=q["contract"], rows=rows)))
