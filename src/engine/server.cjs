// Bootstrap the unmodified Stremio service. Only its HTTP API belongs on
// loopback. Torrent peer sockets are independent of this HTTP server.
'use strict'
const http = require('node:http')
const fs = require('node:fs')
const listen = http.Server.prototype.listen
const ready = Buffer.from('READY\n')
process.umask(0o077)
process.stdin.on('end', () => process.exit(0)).resume()
// The service logs request URLs. The only bytes sent to the parent are READY.
process.stdout.write = () => true
http.Server.prototype.listen = function (port, ...args) {
    if (port === 11470) {
        this.once('listening', () => fs.writeSync(1, ready))
        this.once('error', () => process.exit(2))
        return listen.call(this, port, '127.0.0.1')
    }
    return listen.call(this, port, ...args)
}
require(process.argv[1])
