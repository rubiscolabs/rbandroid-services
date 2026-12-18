// wgpeer: a WireGuard responder for the rbandroid VPN tests. It runs wireguard-go on a userspace network stack
// (golang.zx2c4.com/wireguard/tun/netstack), so it needs no TUN device, no root and no host interface: it only
// binds one UDP port on 127.0.0.1 (the VM guest reaches it as 10.0.2.2:PORT through qemu's user-mode network).
// Inside the tunnel it serves, on its own address (default 10.99.0.1):
//
//	TCP 8080  HTTP: GET /hello answers "hello through the tunnel from <peer address:port>", every request is logged
//	          ("TUNNEL-HTTP ..."), the proof that the guest's decrypted packets arrived here
//	UDP 5353  a DNS responder: every A query is answered 10.99.0.77 (the test resolves "tunnel.test"), logged "TUNNEL-DNS ..."
//	TCP 7007  echo
package main

import (
	"crypto/ecdh"
	"crypto/rand"
	"encoding/base64"
	"encoding/hex"
	"flag"
	"fmt"
	"io"
	"log"
	"net"
	"net/http"
	"net/netip"
	"os"
	"strings"
	"time"

	"golang.zx2c4.com/wireguard/conn"
	"golang.zx2c4.com/wireguard/device"
	"golang.zx2c4.com/wireguard/tun/netstack"
)

func b64hex(s string) string {
	b, err := base64.StdEncoding.DecodeString(s)
	if err != nil || len(b) != 32 {
		log.Fatalf("bad key %q", s)
	}
	return hex.EncodeToString(b)
}

func genkey() {
	k, err := ecdh.X25519().GenerateKey(rand.Reader)
	if err != nil {
		log.Fatal(err)
	}
	fmt.Println(base64.StdEncoding.EncodeToString(k.Bytes()))
	fmt.Println(base64.StdEncoding.EncodeToString(k.PublicKey().Bytes()))
}

func main() {
	if len(os.Args) > 1 && os.Args[1] == "genkey" {
		genkey()
		return
	}
	listen := flag.Int("listen", 51820, "UDP port on 127.0.0.1")
	priv := flag.String("private", "", "peer private key (base64)")
	pub := flag.String("client-public", "", "client public key (base64)")
	addr := flag.String("addr", "10.99.0.1", "address of this peer inside the tunnel")
	client := flag.String("client-addr", "10.99.0.2/32", "allowed ips of the client")
	flag.Parse()
	if *priv == "" || *pub == "" {
		log.Fatal("-private and -client-public are required")
	}
	tun, tnet, err := netstack.CreateNetTUN([]netip.Addr{netip.MustParseAddr(*addr)}, []netip.Addr{netip.MustParseAddr(*addr)}, 1280)
	if err != nil {
		log.Fatal(err)
	}
	dev := device.NewDevice(tun, conn.NewDefaultBind(), device.NewLogger(device.LogLevelVerbose, "WG: "))
	cfg := fmt.Sprintf("private_key=%s\nlisten_port=%d\npublic_key=%s\nallowed_ip=%s\n", b64hex(*priv), *listen, b64hex(*pub), *client)
	if err := dev.IpcSet(cfg); err != nil {
		log.Fatal(err)
	}
	if err := dev.Up(); err != nil {
		log.Fatal(err)
	}
	log.Printf("PEER-READY udp 127.0.0.1:%d tunnel address %s", *listen, *addr)

	// HTTP
	l, err := tnet.ListenTCP(&net.TCPAddr{Port: 8080})
	if err != nil {
		log.Fatal(err)
	}
	mux := http.NewServeMux()
	mux.HandleFunc("/hello", func(w http.ResponseWriter, r *http.Request) {
		log.Printf("TUNNEL-HTTP %s %s from %s ua=%q", r.Method, r.URL.Path, r.RemoteAddr, r.UserAgent())
		fmt.Fprintf(w, "hello through the tunnel from %s\n", r.RemoteAddr)
	})
	mux.HandleFunc("/big", func(w http.ResponseWriter, r *http.Request) {
		log.Printf("TUNNEL-HTTP %s %s from %s", r.Method, r.URL.Path, r.RemoteAddr)
		w.Write([]byte(strings.Repeat("0123456789abcdef", 1<<16))) // 1 MiB: exercises MTU / fragmentation paths
	})
	go http.Serve(l, mux)

	// TCP echo
	e, _ := tnet.ListenTCP(&net.TCPAddr{Port: 7007})
	go func() {
		for {
			c, err := e.Accept()
			if err != nil {
				return
			}
			log.Printf("TUNNEL-ECHO connection from %s", c.RemoteAddr())
			go func() { io.Copy(c, c); c.Close() }()
		}
	}()

	// DNS (UDP 5353 and 53)
	for _, port := range []int{53, 5353} {
		pc, err := tnet.ListenUDP(&net.UDPAddr{Port: port})
		if err != nil {
			log.Fatal(err)
		}
		go func(pc net.PacketConn) {
			buf := make([]byte, 1500)
			for {
				n, from, err := pc.ReadFrom(buf)
				if err != nil {
					return
				}
				if n < 12 {
					continue
				}
				q := buf[:n]
				// name
				i := 12
				var name []string
				for i < n && q[i] != 0 {
					l := int(q[i])
					if i+1+l > n {
						break
					}
					name = append(name, string(q[i+1:i+1+l]))
					i += 1 + l
				}
				qend := i + 1 + 4
				if qend > n {
					continue
				}
				log.Printf("TUNNEL-DNS %s from %s", strings.Join(name, "."), from)
				resp := append([]byte{}, q[:qend]...)
				resp[2], resp[3] = 0x81, 0x80
				resp[6], resp[7] = 0, 1
				resp[8], resp[9], resp[10], resp[11] = 0, 0, 0, 0
				resp = append(resp, 0xc0, 0x0c, 0, 1, 0, 1, 0, 0, 0, 30, 0, 4, 10, 99, 0, 77)
				pc.WriteTo(resp, from)
			}
		}(pc)
	}
	go func() {
		for range time.Tick(5 * time.Second) {
			// keep the process obviously alive in logs
		}
	}()
	select {}
	_ = os.Stdout
}
