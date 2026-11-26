import sys

from pi_client import open_session, send_frame

host = sys.argv[1] if len(sys.argv) > 1 else "127.0.0.1"
sock = open_session(host)
send_frame(sock, host, [90.0] * 33)
print(f"sent udp frame to {host}:6000")
