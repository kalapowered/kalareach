# SPDX-License-Identifier: GPL-3.0-or-later WITH AdditionRef-KalaReach-Plugin-Exception
"""A download server for tests. It prints its port, then serves the folder it is given.

With --cut it breaks off every program download halfway, as a lost connection does.
"""

import functools
import http.server
import sys


class Handler(http.server.SimpleHTTPRequestHandler):
    cut = False

    def copyfile(self, source, outputfile):
        if self.cut and self.path.endswith(".gz"):
            data = source.read()
            outputfile.write(data[: len(data) // 2])
            self.close_connection = True
        else:
            super().copyfile(source, outputfile)

    def log_message(self, *args):
        pass


def main():
    folder, *options = sys.argv[1:]
    Handler.cut = "--cut" in options
    server = http.server.ThreadingHTTPServer(
        ("127.0.0.1", 0), functools.partial(Handler, directory=folder)
    )
    print(server.server_address[1], flush=True)
    server.serve_forever()


if __name__ == "__main__":
    main()
