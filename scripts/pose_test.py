import sys

from pi_client import open_session, send_frame

host = sys.argv[1] if len(sys.argv) > 1 else "127.0.0.1"
angles = [90.0] * 33
angles[14] = 100.0
angles[17] = 40.0
angles[19] = 40.0

sock = open_session(host)
send_frame(sock, host, angles)
print(f"sent udp pose frame to {host}:6000")
