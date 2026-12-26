"""Fail a Windows cross-build if its PE imports need a non-system runtime DLL."""
import argparse
import re
import subprocess

parser = argparse.ArgumentParser()
parser.add_argument("--objdump", required=True)
parser.add_argument("executable")
args = parser.parse_args()

output = subprocess.check_output([args.objdump, "-p", args.executable], text=True)
if not re.search(r"^Subsystem\s+00000002\s", output, re.M):
    raise SystemExit("rdp-use-companion.exe must use the Windows GUI subsystem (00000002)")

imports = sorted(set(re.findall(r"DLL Name:\s*(\S+)", output, re.I)))
allowed = {
    "api-ms-win-core-synch-l1-2-0.dll",
    "api-ms-win-shcore-scaling-l1-1-1.dll",
    "advapi32.dll",
    "bcrypt.dll",
    "bcryptprimitives.dll",
    "crypt32.dll",
    "dbghelp.dll",
    "dwmapi.dll",
    "gdi32.dll",
    "imm32.dll",
    "iphlpapi.dll",
    "kernel32.dll",
    "msvcrt.dll",
    "ncrypt.dll",
    "netapi32.dll",
    "normaliz.dll",
    "ntdll.dll",
    "ole32.dll",
    "oleaut32.dll",
    "propsys.dll",
    "psapi.dll",
    "rpcrt4.dll",
    "secur32.dll",
    "shell32.dll",
    "shlwapi.dll",
    "ucrtbase.dll",
    "user32.dll",
    "userenv.dll",
    "version.dll",
    "winmm.dll",
    "ws2_32.dll",
    "wsock32.dll",
    "wtsapi32.dll",
}
if not imports:
    raise SystemExit("No PE imports found; executable was not inspected")
unexpected = [name for name in imports if name.lower() not in allowed]
if unexpected:
    raise SystemExit("Unexpected non-system DLL dependencies: " + ", ".join(unexpected))
print("Verified Windows system DLL imports only: " + ", ".join(imports))
