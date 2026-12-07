import socket,sys,os,time,threading
D=os.path.dirname(os.path.abspath(__file__))
s=socket.socket(socket.AF_UNIX); s.connect("/tmp/claude-1000/wq/ser")
f=open(f"{D}/serial.log","ab",buffering=0)
# команды: файл cmd.fifo (по строке)
fifo=f"{D}/cmd.fifo"
if not os.path.exists(fifo): os.mkfifo(fifo)
def w():
    while True:
        with open(fifo,"rb") as q:
            for line in q: s.sendall(line)
threading.Thread(target=w,daemon=True).start()
while True:
    c=s.recv(4096)
    if not c: break
    f.write(c)
