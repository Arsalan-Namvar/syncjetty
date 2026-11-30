"""Isolated actual FUSE/TUI/GIO dispatch; controlled provider and browser only."""
import os, pathlib, subprocess, sys, time, pty, fcntl, termios, struct, select
exe, binary, directory = sys.argv[1:]
r=pathlib.Path(directory)
for name in ['runtime','data','config','bin']:(r/name).mkdir(mode=0o700)
(r/'bin'/'syncjetty').symlink_to(binary)
(r/'bin'/'xdg-open').write_text('#!/bin/sh\nprintf "%s\\n" "$1" >> "$SYNCJETTY_NATIVE_ROOT/browser"\n')
(r/'bin'/'xdg-open').chmod(0o700)
env=dict(os.environ,XDG_RUNTIME_DIR=str(r/'runtime'),XDG_STATE_HOME=str(r/'state'),XDG_DATA_HOME=str(r/'data'),XDG_CONFIG_HOME=str(r/'config'),PATH=str(r/'bin')+':'+os.environ['PATH'],SYNCJETTY_NATIVE_ROOT=str(r),SYNCJETTY_NATIVE_CHILD='1')
subprocess.run(['sh','packaging/install-browser-links.sh','install'],env=env,check=True)
master,slave=pty.openpty();fcntl.ioctl(slave,termios.TIOCSWINSZ,struct.pack('HHHH',48,180,0,0))
p=subprocess.Popen([exe,'--exact','native_tui_and_default_application_opening','--nocapture'],env=env,stdin=slave,stdout=slave,stderr=slave);os.close(slave)
buffer=b''
def expect(s):
 global buffer
 end=time.monotonic()+8
 while s.encode() not in buffer:
  if time.monotonic()>end:raise AssertionError((s,buffer[-5000:]))
  if select.select([master],[],[],.1)[0]:buffer+=os.read(master,65536)
 buffer=buffer[buffer.index(s.encode())+len(s):]
try:
 expect('Google Docs browser link');expect('notes.txt.gdoc')
 expect('https://docs.google.com/document/d/doc/edit')
 os.write(master,b'\r')
 for _ in range(100):
  if (r/'browser').exists():break
  time.sleep(.03)
 assert (r/'browser').read_text().splitlines()==['https://docs.google.com/document/d/doc/edit']
 fcntl.ioctl(master,termios.TIOCSWINSZ,struct.pack('HHHH',16,90,0,0));os.write(master,b'\x1b[B')
 expect('Google Sheets browser link');expect('https://docs.google.com/spreadsheets/d/sheet/edit');expect('予算計画')
 fcntl.ioctl(master,termios.TIOCSWINSZ,struct.pack('HHHH',48,180,0,0));os.write(master,b'\x1b[A');expect('Google Docs browser link')
 for name,url in [('notes.txt.gdoc','https://docs.google.com/document/d/doc/edit'),('予算計画と共同編集の長いドキュメント名 budget.pdf.gsheet','https://docs.google.com/spreadsheets/d/sheet/edit'),('talk.gslides','https://docs.google.com/presentation/d/slides/edit')]:
  path=r/'mount'/name
  info=subprocess.check_output(['gio','info','-a','standard::content-type',str(path)],env=env,text=True)
  assert 'application/x-syncjetty-google-document' in info,info
  before=len((r/'browser').read_text().splitlines())
  subprocess.run(['gio','open',str(path)],env=env,check=True)
  for _ in range(100):
   lines=(r/'browser').read_text().splitlines()
   if len(lines)>before:break
   time.sleep(.03)
  assert len(lines)==before+1 and lines[-1]==url,lines
 (r/'deny').touch();before=len((r/'browser').read_text().splitlines())
 subprocess.run(['gio','open',str(r/'mount'/'notes.txt.gdoc')],env=env,check=True)
 expect('Cannot open Google document');expect('offline editing')
 assert len((r/'browser').read_text().splitlines())==before
 (r/'deny').unlink()
 os.write(master,b'q');p.wait(timeout=5);assert p.returncode==0
 print('Actual TUI Enter and GIO default application opened all three native types with correct browser URLs; no exported content.')
finally:
 if p.poll() is None:
  os.write(master,b'q')
  try:p.wait(timeout=5)
  except subprocess.TimeoutExpired:p.kill();p.wait(timeout=5)
 os.close(master)
