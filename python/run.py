"""What Sorcerer starts a script with.

Sorcerer runs this with the script's path and the script's arguments,
and it runs the script as `__main__`, as Python itself would, once two
things are done:

- **The bridge is moved aside.** A script is born with the bridge to
  Sorcerer as its input and its output, which is how the `sorcerer`
  library reaches the agent's tools. They are moved to two descriptors
  of their own, named in `SORCERER_BRIDGE`, so that what a script
  prints is its output and never a request. From here on a script has
  no input, and what it prints goes where its errors go, in the order
  it was written.
- **What a script may import is found**: the folder the script is in,
  the folder it runs in, which is the agent's files, and the `sorcerer`
  library.
"""

import os
import runpy
import sys
import traceback


def main():
    script = sys.argv[1]
    os.environ["SORCERER_BRIDGE"] = "%d,%d" % (os.dup(0), os.dup(1))
    nothing = os.open(os.devnull, os.O_RDONLY)
    os.dup2(nothing, 0)
    os.close(nothing)
    os.dup2(2, 1)

    library = os.path.dirname(os.path.abspath(__file__))
    found = []
    for folder in (os.path.dirname(os.path.abspath(script)), os.getcwd(), library):
        if folder not in found:
            found.append(folder)
    sys.path[0:0] = found
    sys.argv = sys.argv[1:]

    try:
        runpy.run_path(script, run_name="__main__")
    except SystemExit:
        raise
    except BaseException as error:
        # The script's own failure, from the script's own first line:
        # what ran it is no part of it.
        trace = error.__traceback__
        while trace is not None and trace.tb_frame.f_code.co_filename != script:
            trace = trace.tb_next
        traceback.print_exception(type(error), error, trace or error.__traceback__)
        sys.exit(1)


main()
