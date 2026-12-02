"""Actual PTY resolution panel, IPC, mount and controlled Drive acceptance."""
import os,pathlib,pty,fcntl,termios,struct,subprocess,select,time,sys
exe,root=sys.argv[1:];root=pathlib.Path(root);(root/'runtime').mkdir(mode=0o700)
env=dict(os.environ,XDG_RUNTIME_DIR=str(root/'runtime'),XDG_STATE_HOME=str(root/'state'),SYNCJETTY_NAMES_CHILD=str(root))
master,slave=pty.openpty();fcntl.ioctl(slave,termios.TIOCSWINSZ,struct.pack('HHHH',60,180,0,0))
p=subprocess.Popen([exe,'--exact','actual_name_resolution_panel','--nocapture'],stdin=slave,stdout=slave,stderr=slave,env=env,start_new_session=True);os.close(slave);buffer=b''
def expect(text):
 global buffer
 needle=text.encode();end=time.monotonic()+8
 while needle not in buffer:
  if time.monotonic()>end:raise AssertionError((text,buffer.decode(errors='replace')))
  if select.select([master],[],[],.1)[0]:buffer+=os.read(master,65536)
 buffer=buffer[buffer.index(needle)+len(needle):]
try:
 expect('same');os.write(master,b'N');expect('NAME RESOLUTION PANEL');expect('duplicate sibling name');expect('Rename: permitted');expect('Inspection: permitted')
 os.write(master,b'D');expect('Inspection destination');os.write(master,str(root/'inspection').encode()+b'\r')
 expect('Inspection copy saved durably')
 end=time.monotonic()+8
 while not (root/'inspection').exists():
  if time.monotonic()>end:raise AssertionError('inspection not published')
  time.sleep(.02)
 assert (root/'inspection').read_bytes()==b'inspect'
 os.write(master,b'R');expect('Rename on Google Drive');os.write(master,b'discard\x1b');time.sleep(.1)
 # Create a retained, wrapping check error before opening the compact editor.
 os.write(master,b'o');expect('Work offline')
 os.write(master,b's');expect('Check failed:');expect('Work offline is enabled')
 fcntl.ioctl(master,termios.TIOCSWINSZ,struct.pack('HHHH',10,80,0,0))
 buffer=b'';os.write(master,b'R');expect('Rename on Google Drive:')
 os.write(master,b'compact');expect('compact');expect('Enter confirms | Esc cancels')
 os.write(master,b'\x1b');time.sleep(.1)
 buffer=b'';os.write(master,b'D');expect('Inspection destination:')
 os.write(master,b'compact-inspection');expect('compact-inspection');expect('Enter confirms | Esc cancels')
 os.write(master,b'\x1b');time.sleep(.1)
 fcntl.ioctl(master,termios.TIOCSWINSZ,struct.pack('HHHH',60,180,0,0))
 os.write(master,b'o');expect('Online - o works offline')
 os.write(master,b'R');expect('Rename on Google Drive');os.write(master,b'resolveX\x7fd\r');expect('Remote rename completed');expect('resolved')
 assert (root/'mount'/'resolved').read_bytes()==b'inspect'
 os.write(master,b'q');p.wait(timeout=5);assert p.returncode==0
 print('Actual resolution panel showed hold and current permissions; inspection copied exact bytes; Escape cancelled and Backspace edited remote rename; mounted contents verified.')
finally:
 if p.poll() is None:p.kill();p.wait()
 os.close(master)
