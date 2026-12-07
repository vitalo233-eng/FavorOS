import sys,socket,time
s=socket.socket(socket.AF_UNIX); s.connect("/tmp/claude-1000/wq/mon"); time.sleep(0.15)
try: s.recv(65536)
except: pass
m={';':'semicolon','&':'shift-7','"':'shift-apostrophe','$':'shift-4','(':'shift-9',')':'shift-0',',':'comma','@':'shift-2','#':'shift-3','!':'shift-1','+':'shift-equal','<':'shift-comma','~':'shift-grave_accent',' ':'spc','/':'slash','-':'minus','.':'dot','|':'shift-backslash','_':'shift-minus','>':'shift-dot','\n':'ret','*':'shift-8',"'":'apostrophe','=':'equal',':':'shift-semicolon'}
for ch in sys.argv[1]:
    k=m.get(ch, ('shift-'+ch.lower()) if ch.isupper() else ch)
    s.sendall(f"sendkey {k}\n".encode()); time.sleep(0.04)
s.close()
