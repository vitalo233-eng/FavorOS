import sys,time,os,uuid
D=os.path.dirname(os.path.abspath(__file__)); log=f"{D}/serial.log"
cmd=sys.argv[1]; tmo=float(sys.argv[2]) if len(sys.argv)>2 else 60
tag=uuid.uuid4().hex[:8]; start=os.path.getsize(log)
open(f"{D}/cmd.fifo","w").write(f"{cmd}; echo END{tag}$?\n")
t=time.time()
while time.time()-t<tmo:
    data=open(log,"rb").read()[start:].decode(errors="replace")
    i=data.find(f"END{tag}",data.find(f"echo END{tag}")+10 if f"echo END{tag}" in data else 0)
    if i>=0 and data[i:i+12].strip()!=f"END{tag}$?":
        print(data[:i+14].replace("\r","")); sys.exit(0)
    time.sleep(0.5)
print("TIMEOUT\n"+open(log,"rb").read()[start:].decode(errors="replace")[-3000:])
