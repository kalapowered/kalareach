// SPDX-License-Identifier: GPL-3.0-or-later WITH AdditionRef-KalaReach-Plugin-Exception

// A page of a computer's web app may ask for another port of "localhost", such as its API. The web
// view would ask this phone, where any app can listen, and would send it the page's cookies. It can't
// be told to take "localhost" through a proxy, so those addresses are blocked here, all but the
// doors that this screen has open. A script tells the app what was asked for, so that it can offer
// the computer's port.

import WebKit

enum PhonePorts {
    /// Every name and address by which the web view means the phone it runs on, as it writes them
    /// in an address.
    private static let names = [
        #"localhost\.?"#, #"[^/?#:@]*\.localhost\.?"#, #"127\.[0-9.]+"#, #"0\.0\.0\.0"#,
        #"\[::1?\]"#, #"\[::ffff:7f[0-9a-f][0-9a-f]:[0-9a-f]+\]"#, #"\[::ffff:0:0\]"#,
    ]

    /// Whether a host, as an address of the web view writes it, is one of them.
    static func isPhone(_ host: String) -> Bool {
        let name = host.lowercased().trimmingCharacters(in: CharacterSet(charactersIn: ".[]"))
        return name == "localhost" || name.hasSuffix(".localhost")
            || ["0.0.0.0", "::", "::1", "::ffff:0:0"].contains(name)
            || name.hasPrefix("127.") && name.allSatisfy { $0.isNumber || $0 == "." }
            || name.wholeMatch(of: /::ffff:7f[0-9a-f]{2}:[0-9a-f]{1,4}/) != nil
    }

    /// A content rule list: nothing that means this phone is reached, but on `ports`.
    static func rules(open ports: [UInt16]) -> String {
        let blocked = names.map { (#"^[a-z]+://([^/?#]*@)?"# + $0 + "[:/]", "block") }
        // An address leaves out its scheme's own port.
        let open =
            ports.map { "^[a-z]+://localhost:\($0)/" }
            + (ports.contains(80) ? ["^http://localhost/", "^ws://localhost/"] : [])
        let allowed = open.map { ($0, "ignore-previous-rules") }
        let rules = (blocked + allowed).map { filter, action in
            ["trigger": ["url-filter": filter], "action": ["type": action]]
        }
        return String(decoding: try! JSONSerialization.data(withJSONObject: rules), as: UTF8.self)
    }

    /// Runs in every frame of a page, and posts the port to `asked` when the page asks for another
    /// port of this phone. Only for what the app says: the rules block, with or without it.
    static let script = """
        (() => {
          const tell = (address) => {
            let url
            try { url = new URL(address, document.baseURI) } catch { return }
            const host = url.hostname.replace(/\\.$/, '')
            if (!/^(localhost|.*\\.localhost|127\\.[0-9.]+|0\\.0\\.0\\.0|\\[::1?\\])$/.test(host)) return
            const secure = /^(https|wss):$/.test(url.protocol)
            const port = url.port || (secure ? '443' : '80')
            if (port !== (location.port || '80')) {
              window.webkit.messageHandlers.asked.postMessage({ port: Number(port), secure })
            }
          }
          const get = window.fetch
          window.fetch = function (what, options) {
            tell(what instanceof Request ? what.url : what)
            return get.call(this, what, options)
          }
          const open = XMLHttpRequest.prototype.open
          XMLHttpRequest.prototype.open = function (method, address) {
            tell(address)
            return open.apply(this, arguments)
          }
          for (const name of ['WebSocket', 'EventSource']) {
            window[name] = new Proxy(window[name], {
              construct: (real, given, made) => {
                tell(given[0])
                return Reflect.construct(real, given, made)
              }
            })
          }
          addEventListener('error', (event) => {
            const what = event.target
            if (what && (what.src || what.href)) tell(what.src || what.href)
          }, true)
        })()
        """
}
