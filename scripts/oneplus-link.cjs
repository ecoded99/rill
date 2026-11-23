// Link emulator for the isolated OnePlus fixture. Only the two test ICE ports use this path.
const dgram = require('node:dgram');
const fs = require('node:fs');
const path = require('node:path');
const { performance } = require('node:perf_hooks');
const lab = path.resolve('.rill-test');
const host = process.env.RILL_LAB_HOST_IP;
const phone = process.env.RILL_LAB_PHONE_IP;
if (!host || !phone) throw new Error('Both test IPv4 addresses are required');
const ingress = dgram.createSocket('udp4');
const egress = dgram.createSocket('udp4');
const ports = {};
let config;
let epoch = 0;
let randomState = 1;
const counters = () => ({ packets: 0, loss: 0, overflow: 0, gated: 0, sent: 0, bytes: 0, free: 0 });
const down = counters(), up = counters();
function random() {
  randomState = (Math.imul(randomState, 1664525) + 1013904223) >>> 0;
  return randomState / 4294967296;
}
function refresh() {
  for (const side of ['phone', 'host']) {
    try { ports[side] = Number(fs.readFileSync(path.join(lab, 'shaper-' + side + '-port'), 'utf8')); } catch {}
  }
  let next;
  try { next = JSON.parse(fs.readFileSync(path.join(lab, 'pan-link.json'), 'utf8')); } catch { return; }
  if (next.id !== config?.id) {
    epoch++;
    config = next;
    randomState = next.seed >>> 0;
    Object.assign(down, counters());
    Object.assign(up, counters());
  }
  fs.writeFileSync(path.join(lab, 'pan-counters.json'), JSON.stringify({ id: config.id, down, up }));
}
function wire(input, output, source, dest, dir, rateKey) {
  input.on('message', (packet, sender) => {
    if (!config || sender.address !== (source === 'phone' ? phone : host) ||
        sender.port !== ports[source] || !ports[dest]) return;
    dir.packets++;
    if (config.gate === true || config.gate === (source === 'host' ? 'down' : 'up')) {
      dir.gated++;
      return;
    }
    if (random() < config.loss) { dir.loss++; return; }
    const gen = epoch, port = ports[dest], rate = config[rateKey];
    const bytes = packet.length + 28;
    const delay = Math.max(0, config.delay + (random() * 2 - 1) * config.jitter);
    setTimeout(() => {
      if (gen !== epoch) return;
      const now = performance.now();
      if (dir.free - now > 450) { dir.overflow++; return; }
      dir.free = Math.max(now, dir.free) + bytes * 8000 / rate;
      setTimeout(() => {
        if (gen !== epoch) return;
        output.send(packet, port, dest === 'phone' ? phone : host);
        dir.sent++;
        dir.bytes += bytes;
      }, Math.max(0, dir.free - now));
    }, delay);
  });
}
refresh();
setInterval(refresh, 50);
wire(ingress, egress, 'phone', 'host', up, 'uplink');
wire(egress, ingress, 'host', 'phone', down, 'downlink');
ingress.bind(35991, host);
egress.bind(35992, host);
