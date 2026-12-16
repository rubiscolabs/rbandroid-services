//! `rbnetcheck`: run it in the VM with `tools/vm/run.sh --net` to check the NIC, DNS and the validation probe
//! (docs/VM.md `--net`). Brings eth0 up like `rbinit --net`, resolves names through the stub resolver and runs the probe.
use std::time::Duration;

use rbnet::dns::{DnsContext, Resolver, StubResolver, UdpTransport, AF_INET};
use rbnet::probe;

fn main() {
    let c = match rbinit::net::bring_up(std::path::Path::new("/")) {
        Ok(c) => c,
        Err(e) => {
            eprintln!("rbnetcheck: FAIL eth0: {e}");
            std::process::exit(1);
        }
    };
    println!("rbnetcheck: eth0 {} gw {} dns {}", c.address.address, c.gateway, c.dns);
    let r = StubResolver::new(UdpTransport { timeout: Duration::from_secs(3) });
    let ctx = DnsContext { net_id: 0, servers: vec![c.dns.into()], domains: vec![], mark: 0 };
    let mut bad = 0;
    for h in ["connectivitycheck.gstatic.com", "f-droid.org"] {
        match r.gethostbyname(&ctx, h, AF_INET) {
            Ok(e) => println!("rbnetcheck: DNS {h} -> {:?}", e.addrs),
            Err(e) => {
                println!("rbnetcheck: FAIL DNS {h}: EAI {e}");
                bad += 1;
            }
        }
    }
    let resolve = |h: &str| r.gethostbyname(&ctx, h, AF_INET).map(|e| e.addrs).map_err(|e| std::io::Error::other(format!("EAI {e}")));
    for url in ["http://connectivitycheck.gstatic.com/generate_204", "http://f-droid.org/"] {
        let v = probe::probe_http(&probe::parse_http_url(url).unwrap(), &resolve, 0, Duration::from_secs(10));
        println!("rbnetcheck: GET {url} -> {v:?}");
        if url.ends_with("generate_204") && !v.is_valid() {
            bad += 1;
        }
    }
    println!("rbnetcheck: {}", if bad == 0 { "OK" } else { "FAILED" });
    std::process::exit(bad);
}
