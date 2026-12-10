#!/bin/sh
# What `scripts/image-check.sh` runs in the image: see there.
set -eu

# The program is there and runs, and so are the Python and the pip.
sorcerer --schema > /dev/null
python3 -m pip --version > /dev/null
id script > /dev/null

# No socket is anywhere in the image for a script to connect to: what
# confines a script does not stop it connecting to one that anyone may
# write to.
if [ -n "$(find / -xdev -type s 2> /dev/null)" ]; then
    echo "the image has a socket in it"
    exit 1
fi

# What the tool makes before it runs a script: the folders, the
# account's, and the environment.
mkdir -p /sorcerer/files /sorcerer/run/check/tmp
chown script:script /sorcerer/files /sorcerer/run/check/tmp
python3 -m venv --without-pip /sorcerer/env

cat > /sorcerer/run/check/script.py << 'PY'
import os, socket, sys, tempfile

import sorcerer


def refused(attempt):
    try:
        attempt()
    except OSError:
        return True


assert (os.getuid(), os.getpid(), os.getcwd()) == (61234, 1, "/sorcerer/files")
assert sys.prefix == "/sorcerer/env", sys.prefix
assert refused(lambda: open("/etc/shadow").read())
assert refused(lambda: open("/usr/local/bin/sorcerer", "rb").read(1))
assert refused(lambda: open("/.diverge/DIVERGE.md").read())
assert refused(lambda: os.listdir("/proc"))
assert refused(lambda: socket.socket(socket.AF_INET))
assert refused(lambda: open("/usr/local/lib/sorcerer/x", "w"))
assert refused(lambda: open("/sorcerer/env/x", "w"))
assert os.system("id") != 0
open("kept.txt", "w").write("kept")
with tempfile.NamedTemporaryFile() as scratch:
    scratch.write(b"x")
# The library is there, and with no one at the other end of the bridge it says so.
try:
    sorcerer.list_tools()
except sorcerer.BridgeError:
    pass
else:
    raise AssertionError("the library answered with no one to ask")
print("SCRIPT OK")
PY

# The order the tool gives its launcher, as `run.rs` makes it.
order=$(
    python3 - << 'PY'
import json, os, platform

print(json.dumps({
    "program": "/sorcerer/env/bin/python",
    "arguments": ["-I", "-B", "-u", "-X", "utf8", "/usr/local/lib/sorcerer/run.py", "/sorcerer/run/check/script.py"],
    "environment": [["HOME", "/sorcerer/files"], ["TMPDIR", "/sorcerer/run/check/tmp"], ["PATH", "/usr/bin"], ["USER", "script"], ["LOGNAME", "script"], ["LANG", "C.UTF-8"]],
    "directory": "/sorcerer/files",
    "account": [61234, 61234],
    "read": ["/usr/lib", "/lib", "/sorcerer/env", "/usr/local/lib/sorcerer", "/sorcerer/run/check"],
    "execute": [os.path.realpath("/sorcerer/env/bin/python"), "/lib/ld-musl-%s.so.1" % platform.machine()],
    "write": ["/sorcerer/files", "/sorcerer/run/check/tmp", "/dev/shm"],
    "largest_file": 268435456,
}))
PY
)

# The script's output is where its errors go; its input and its output
# as it is born are the bridge, with no one at the other end here.
said=$(sorcerer --launch "$order" 2>&1 > /dev/null < /dev/null) || {
    echo "$said"
    echo "IMAGE CHECK FAILED"
    exit 1
}
echo "$said"
[ "$said" = "SCRIPT OK" ]
[ "$(stat -c %U /sorcerer/files/kept.txt)" = script ]
echo "IMAGE CHECK OK"
