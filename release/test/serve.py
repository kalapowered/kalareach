# SPDX-License-Identifier: GPL-3.0-or-later WITH AdditionRef-KalaReach-Plugin-Exception
"""A download server for tests. It prints its port, then serves the folder it is given.

With --cut it breaks off every program download halfway, as a lost connection does. While the
folder has a file "slow", program downloads trickle in for that many seconds, and while it has a
file "cut", they break off at the end.
"""

import functools
import http.server
import os
import sys
import time


class Handler(http.server.SimpleHTTPRequestHandler):
    cut = False

    def copyfile(self, source, outputfile):
        if not self.path.endswith(".gz"):
            super().copyfile(source, outputfile)
            return
        data = source.read()
        slow = os.path.join(self.directory, "slow")
        if os.path.exists(slow):
            with open(slow) as file:
                seconds = int(file.read())
            half = len(data) // 2
            step = len(data) // seconds + 1
            for at in range(0, half, step):
                outputfile.write(data[at : min(at + step, half)])
                outputfile.flush()
                time.sleep(2)
            data = data[half:]
        if self.cut or os.path.exists(os.path.join(self.directory, "cut")):
            outputfile.write(data[: len(data) // 2])
            self.close_connection = True
        else:
            outputfile.write(data)

    def log_message(self, *args):
        pass


def main():
    folder, *options = sys.argv[1:]
    Handler.cut = "--cut" in options
    server = http.server.ThreadingHTTPServer(
        ("127.0.0.1", 0), functools.partial(Handler, directory=folder)
    )
    # A test that ends removes its box in the middle of a download, which is nothing to report.
    server.handle_error = lambda *_: None
    print(server.server_address[1], flush=True)
    server.serve_forever()


if __name__ == "__main__":
    main()
