"""Disposable #85 acceptance: real daemon + real Electron + external portal + AT-SPI.
Run from repository root: python3 docs/prototypes/stack85/run.py SETTINGS_TEST_EXECUTABLE
"""
import importlib.util
import json
import os
import pathlib
import subprocess
import sys
import tempfile
import time

HERE = pathlib.Path(__file__).resolve().parent
REPO = HERE.parents[2]
EXE = pathlib.Path(sys.argv[1]).resolve()
ROOT = pathlib.Path(tempfile.mkdtemp(prefix='sj85-'))
# Reuse existing public IPC, private bus, and real accessibility observer utilities.
sys.argv = [str(REPO/'tests/support/settings.py'), str(EXE), str(ROOT)]
spec = importlib.util.spec_from_file_location('desktop_acceptance', REPO/'tests/support/settings.py')
helper = importlib.util.module_from_spec(spec); spec.loader.exec_module(helper)
print('Private evidence:', ROOT, flush=True)
for name in ('runtime','state'): (ROOT/name).mkdir(mode=0o700)
with helper.PrivateBus(ROOT/'session') as bus, helper.desktop_accessibility(ROOT/'accessibility') as accessibility, (ROOT/'daemon.log').open('wb') as log:
    info=helper.Gio.DBusNodeInfo.new_for_xml('<node><interface name="org.a11y.Bus"><method name="GetAddress"><arg type="s" direction="out"/></method></interface></node>')
    def address(connection,sender,path,interface,method,parameters,invocation):
        invocation.return_value(helper.GLib.Variant('(s)',(accessibility.address,)))
    bus.connection.register_object('/org/a11y/bus',info.interfaces[0],address,None,None)
    helper.Gio.bus_own_name_on_connection(bus.connection,'org.a11y.Bus',helper.Gio.BusNameOwnerFlags.NONE,None,None)
    status_info=helper.Gio.DBusNodeInfo.new_for_xml('<node><interface name="org.a11y.Status"><property name="IsEnabled" type="b" access="read"/><property name="ScreenReaderEnabled" type="b" access="read"/></interface></node>')
    bus.connection.register_object('/org/a11y/bus',status_info.interfaces[0],None,lambda *args:helper.GLib.Variant('b',True),None)
    env = dict(os.environ, DBUS_SESSION_BUS_ADDRESS=bus.address, XDG_RUNTIME_DIR=str(ROOT/'runtime'), XDG_STATE_HOME=str(ROOT/'state'), SYNCJETTY_SETTINGS_ROOT=str(ROOT), SYNCJETTY_SETTINGS_CHILD='daemon', STACK85_ROOT=str(ROOT), STACK85_SOCKET=str(ROOT/'runtime/syncjetty/control.sock'))
    env['ACCESSIBILITY_ENABLED']='1'
    wayland = os.environ.get('WAYLAND_DISPLAY')
    if wayland and not pathlib.Path(wayland).is_absolute(): env['WAYLAND_DISPLAY'] = str(pathlib.Path(os.environ['XDG_RUNTIME_DIR'])/wayland)
    daemon = subprocess.Popen([str(EXE),'--exact','graphical_settings_on_real_desktop','--nocapture'],env=env,stdout=log,stderr=log)
    portal = None
    try:
        helper.until('owned daemon',lambda:helper.request(ROOT))
        for identity in ('alice','bob'):
            (ROOT/'next-identity').write_text(identity)
            helper.request(ROOT,{'Connect':{'reconnect':None}})
            helper.until('connected '+identity,lambda:any(a['identity']['id']==identity and not a['needs_reconnect'] for a in helper.request(ROOT)['accounts']))
        portal = subprocess.Popen(['python3',str(HERE/'portal.py'),'fixture'],env=env,stdin=subprocess.PIPE,stdout=log,stderr=log,text=True)
        def desktop(value):
            portal.stdin.write(json.dumps(value)+'\n'); portal.stdin.flush()
        for backend in ('wayland','x11'):
            assert env.get('WAYLAND_DISPLAY' if backend=='wayland' else 'DISPLAY'), backend+' prerequisite missing'
            helper.request(ROOT,{'SetPaused':{'account_id':'bob','paused':False}})
            desktop({'color-scheme':1,'accent-color':[0.094,0.357,0.616]})
            before=helper.request(ROOT)
            (ROOT/(backend+'-before.json')).write_text(json.dumps(before,indent=2))
            child=subprocess.Popen(['/usr/bin/node',str(HERE/'capture.cjs')],env=dict(env,STACK85_BACKEND=backend),stdout=log,stderr=log)
            try:
                helper.until('renderer keyboard action',lambda:(ROOT/(backend+'-paused')).exists(),timeout=20)
                after=helper.request(ROOT)
                assert not next(a for a in before['accounts'] if a['identity']['id']=='bob')['paused']
                assert next(a for a in after['accounts'] if a['identity']['id']=='bob')['paused']
                assert next(a for a in before['accounts'] if a['identity']['id']=='alice') == next(a for a in after['accounts'] if a['identity']['id']=='alice'), 'Other account changed'
                (ROOT/(backend+'-after.json')).write_text(json.dumps(after,indent=2))
                # Observe the actual native accessibility tree, not DOM-only claims.
                (ROOT/(backend+'-tree.txt')).write_text('\n'.join(f'{n.get_role_name()}: {n.get_name()}' for n in helper.walk(helper.Atspi.get_desktop(0),depth=-20)))
                def controls():
                    nodes=[n for n in helper.walk(helper.Atspi.get_desktop(0),depth=-20) if n.get_name()=='Resume background work' and n.get_action_iface()]
                    return nodes
                nodes=helper.until('native AT-SPI actionable Resume',controls)
                (ROOT/(backend+'-atspi.json')).write_text(json.dumps([{'name':n.get_name(),'role':n.get_role_name(),'actions':n.get_action_iface().get_n_actions()} for n in nodes],indent=2))
                assert nodes[0].get_action_iface().do_action(0), 'Native AT-SPI Resume refused'
                helper.wait_account(ROOT,'bob',lambda a:not a['paused'])
                pause=helper.until('native Pause control',lambda:next((n for n in helper.walk(helper.Atspi.get_desktop(0),depth=-20) if n.get_name()=='Pause background work' and n.get_action_iface()),None))
                assert pause.get_action_iface().do_action(0), 'Native AT-SPI Pause refused'
                helper.wait_account(ROOT,'bob',lambda a:a['paused'])
                desktop({'color-scheme':2,'accent-color':[0.596,0.255,0.404]})
                helper.until('mixed manual appearance',lambda:(ROOT/(backend+'-mixed-appearance')).exists(),timeout=20)
                desktop({'color-scheme':2,'accent-color':[0.220,0.408,0.239]})
                helper.until('mixed manual accent',lambda:(ROOT/(backend+'-mixed-accent')).exists(),timeout=20)
                desktop({'color-scheme':1,'accent-color':[0.596,0.255,0.404]})
                helper.until('manual independent selection',lambda:(ROOT/(backend+'-manual')).exists(),timeout=20)
                desktop({})
                assert child.wait(timeout=20)==0, 'Renderer acceptance failed; see daemon.log'
                print('PASS',backend,'real daemon targeted pause; alice unchanged; native AT-SPI action; live portal and keyboard/render checks',flush=True)
            finally:
                if child.poll() is None: child.terminate(); child.wait(timeout=5)
    finally:
        if portal and portal.poll() is None: portal.terminate(); portal.wait(timeout=3)
        if daemon.poll() is None:
            helper.request(ROOT,'Quit')
            assert daemon.wait(timeout=8)==0, 'Owned daemon safe Quit failed'
        helper.stop_fixture_trays(env)
print('Evidence retained:',ROOT,flush=True)
