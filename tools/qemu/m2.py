import socket,time,sys,os
D=os.path.dirname(os.path.abspath(__file__))
s=socket.socket(socket.AF_UNIX); s.connect("/tmp/claude-1000/wq/mon"); time.sleep(0.15)
try: s.recv(65536)
except: pass
def send(c,w=0.016): s.sendall((c+"\n").encode()); time.sleep(w)
a=sys.argv[1:]; i=0
while i<len(a):
    c=a[i]
    if c=="rel":  # rel dx dy step
        dx,dy,st=int(a[i+1]),int(a[i+2]),int(a[i+3]); n=max(abs(dx),abs(dy))//st or 1
        for k in range(n): send(f"mouse_move {round(dx*(k+1)/n)-round(dx*k/n)} {round(dy*(k+1)/n)-round(dy*k/n)}",0.016)
        i+=4
    elif c=="down": send("mouse_button 1",0.1); i+=1
    elif c=="up": send("mouse_button 0",0.1); i+=1
    elif c=="dump": send(f"screendump {D}/{a[i+1]}.ppm",0.0); i+=2
    elif c=="wait": time.sleep(float(a[i+1])); i+=2
s.close()
