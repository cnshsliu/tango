"""Opt-in SSH acceptance: python3 scripts/swarm-ssh-e2e.py <ssh-alias> <absolute-remote-runtime>.
The alias must have an already authenticated, host-pinned Linux operator connection.
An isolated sshd -i uses that stream instead of a listening port. Only public keys cross machines.
"""
import hashlib, json, os, pathlib, re, selectors, shlex, subprocess, sys, tempfile

if not __debug__:
    raise RuntimeError('Run without -O; this acceptance test uses assertions')

ssh = ['/usr/bin/ssh', '-oBatchMode=yes', '-oStrictHostKeyChecking=yes', *shlex.split(os.getenv('SWARM_TEST_SSH_OPTIONS','')), sys.argv[1]]
binary = sys.argv[2]
if not re.fullmatch(r'/[A-Za-z0-9_./-]+', binary) or sys.argv[1].startswith('-'):
    raise ValueError('Expected a pinned SSH destination and absolute Runtime path')

def remote(cmd, data=''):
    return subprocess.run(ssh+[cmd], input=data, text=True, capture_output=False, stdout=subprocess.PIPE, check=True, timeout=40).stdout.strip()

home = remote('pwd')
if not home.startswith('/home/') or not home[6:].isalnum():
    raise RuntimeError('Use a dedicated Linux test account under /home')
base = remote('umask 077; mktemp -d "$HOME/swarm-test.XXXXXXXX"')
if not base.startswith(home+'/swarm-test.') or not base[len(home+'/swarm-test.'):].isalnum():
    raise RuntimeError('Unexpected temporary path')
root = base+'/runtime'
def rpc(method, **params):
    return json.loads(remote(f'{binary} rpc {method} --root {root} --file -', json.dumps(params)))

try:
    with tempfile.TemporaryDirectory() as td:
        d = pathlib.Path(td)
        subprocess.run(['ssh-keygen','-q','-t','ed25519','-N','','-f',str(d/'key')],check=True)
        pub = (d/'key.pub').read_text()
        hostkey = remote(f'cd {base} && ssh-keygen -q -t ed25519 -N "" -f host && cat host.pub')
        remote(f'umask 077; cat > {base}/authorized',f'restrict,command="{binary} remote-gateway --root {root} --node alpha" '+pub)
        remote(f'umask 077; cat > {base}/config', f'''HostKey {base}/host
AuthorizedKeysFile {base}/authorized
AuthenticationMethods publickey
PasswordAuthentication no
KbdInteractiveAuthentication no
DisableForwarding yes
PermitTTY no
UsePAM no
''')
        proxy = shlex.join(ssh+[f'/usr/sbin/sshd -i -e -f {base}/config'])
        (d/'hosts').write_text('swarmtest '+hostkey+'\n')
        (d/'config').write_text(f'''Host swarmtest
 HostName swarmtest
 User {remote('id -un')}
 ProxyCommand {proxy}
 IdentitiesOnly yes
 IdentityFile "{d}/key"
 UserKnownHostsFile "{d}/hosts"
 StrictHostKeyChecking yes
''')
        wrapper = d/'ssh'
        wrapper.write_text('#!/bin/sh\nexec /usr/bin/ssh -F '+shlex.quote(str(d/'config'))+' "$@" 2>>'+shlex.quote(str(d/'ssh.log'))+'\n')
        wrapper.chmod(0o700)
        rpc('node.admit',identity='alpha',capabilities=['study'],maxConcurrency=1,cpuCores=1,maxReservedCny=6,maxLeaseCny=2,requireConfined=True)
        cfg = dict(command='printf proof > "$SWARM_REPORT_PATH"', scratch=str(d/'scratch'),capabilities=['study'], heartbeatSeconds=1)
        def worker():
            (d/'worker.json').write_text(json.dumps(cfg))
            ret=subprocess.run([os.getenv('SWARM_TEST_BIN','target/debug/tango-swarm-runtime'),'remote-worker','--host','swarmtest','--config',str(d/'worker.json'),'--once'],env=dict(os.environ,PATH=td+':'+os.environ['PATH']),timeout=45)
            if ret.returncode:
                print((d/'ssh.log').read_text(),file=sys.stderr)
                ret.check_returncode()
        worker()
        s=rpc('swarm.create',goal='study',mode='research',autoPlan=False,autoTeam=False,autonomy='guarded',budgetCny=10)['swarmId']
        rpc('member.add',swarmId=s,nodeId='alpha',role='implementer',name='one',capabilities=['study'])
        t=rpc('task.create',swarmId=s,title='brief',risk='medium',requiredCapabilities=['study'])['taskId']
        cfg['swarmId']=s
        worker()
        task=rpc('task.get',taskId=t)
        digest=hashlib.sha256(b'proof').hexdigest()
        assert task['task']['status']=='review' and task['deliverables'][0]['digest']==digest,task
        reviewer=rpc('member.add',swarmId=s,name='review',role='reviewer',capabilities=['review'])['memberId']
        assert rpc('task.review',taskId=t,reviewerMemberId=reviewer,approved=True,evidence=dict(digest=digest,verdict='verified'))['status']=='completed'
        nxt=rpc('task.create',swarmId=s,title='consumer',risk='low',dependsOn=[t],requiredCapabilities=['study'])['taskId']
        cfg['command']='cat "$SWARM_INPUTS_DIR"/report-*.md > "$SWARM_REPORT_PATH"'
        worker()
        task=rpc('task.get',taskId=nxt)
        assert task['task']['status']=='completed' and task['deliverables'][0]['digest']==digest,task
        assert rpc('node.capacity',nodeId='alpha')['held']['claims']==0
        print('PASS SSH forced command: idle, report, independent review, dependency bytes, reservation release',digest)

        # Keep a real SSH channel open across Runtime shutdown. Its old lease
        # cannot publish after the restarted Runtime grants a new attempt.
        retry = rpc('task.create', swarmId=s, title='restart', risk='low',
                    requiredCapabilities=['study'])['taskId']
        with subprocess.Popen([str(wrapper), '-T', 'swarmtest'], stdin=subprocess.PIPE,
                              stdout=subprocess.PIPE, text=True) as channel:
            def exchange(method, **params):
                frame = dict(id=1, method='remote.' + method, params=params)
                print(json.dumps(frame), file=channel.stdin, flush=True)
                with selectors.DefaultSelector() as events:
                    events.register(channel.stdout, selectors.EVENT_READ)
                    if not events.select(timeout=20):
                        raise TimeoutError(method)
                line = channel.stdout.readline()
                return json.loads(line) if line else None

            try:
                session = exchange('connect', capabilities=['study'], protocolVersion=1,
                                   sandboxEnforced=True, cpuCores=1, maxConcurrency=1)['result']['sessionId']
                old = exchange('claim', sessionId=session, swarmId=s)['result']['assignment']
                assert old['taskId'] == retry and old['attempt'] == 1
                proof = dict(sessionId=session, leaseId=old['leaseId'], fencingToken=old['fencingToken'])
                renewed = exchange('heartbeat', **proof)['result']['renewed']
                assert renewed[0]['leaseId'] == old['leaseId']
                assert rpc('node.capacity', nodeId='alpha')['held']['claims'] == 1
                remote(f'{binary} stop --root {root}')
                assert rpc('node.capacity', nodeId='alpha')['held']['claims'] == 0
                try:
                    rejected = exchange('finish', reportText='stale', **proof)
                    assert rejected is None or rejected['ok'] is False
                except BrokenPipeError:
                    pass
                assert not rpc('task.get', taskId=retry)['deliverables']
            finally:
                channel.terminate()
                try:
                    channel.wait(timeout=5)
                except subprocess.TimeoutExpired:
                    channel.kill()
        cfg['command'] = 'printf "attempt:%s" "$SWARM_ATTEMPT" > "$SWARM_REPORT_PATH"'
        worker()
        result = rpc('task.get', taskId=retry)
        assert result['task']['status'] == 'completed', result
        assert result['deliverables'][0]['digest'] == hashlib.sha256(b'attempt:2').hexdigest()
        assert rpc('node.capacity', nodeId='alpha')['held']['claims'] == 0
        print('PASS SSH heartbeat, Runtime restart, stale publication refusal, attempt 2, capacity released')
finally:
    remote(f'if test -f {root}/runtime.json; then {binary} stop --root {root} || exit 1; fi; rm -rf -- {base}')
