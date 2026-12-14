#!/usr/bin/env python3
"""Explicit local-only context for reviewed *synthetic* Docker fixtures.

This checks a receipt already approved outside the program; it does not
authenticate a receipt supplied by an unknown person or authorize a deployment.
"""
import json
import os
from pathlib import Path
import re
import stat
import subprocess
import sys

DOCKER = ['docker','--host','unix:///var/run/docker.sock']
IMAGE_TAG = 'tarkovstats-native-site-preview:ci'
CADDY = 'caddy@sha256:040e9f7480b80b6d4a7e5013a21159b950a63dcbdb956e38abe2387fb28d9ec0'
LABEL = 'org.tarkovstats.synthetic-fixture-owner'
PRODUCTION_NAMES = re.compile(r'^/?(?:tarkovstats(?:[-_:.]|$)|players_data$)',re.I)
MAX_RECEIPT = 4096

class Rejected(RuntimeError):
    pass

def need(ok,reason):
    if not ok:
        raise Rejected(reason)

def run(args, cwd=None):
    # No inherited DOCKER_CONTEXT, DOCKER_CONFIG, proxies/auth, or .env-based
    # downloads. The exact local Unix socket is fixed in each Docker command.
    try:
        p = subprocess.run(args,cwd=cwd,env={'PATH':'/usr/bin:/bin:/usr/local/bin','HOME':'/nonexistent'},
                           capture_output=True,text=True,timeout=12)
    except (OSError,subprocess.TimeoutExpired):
        raise Rejected('fixture preflight command unavailable') from None
    need(p.returncode==0,'fixture preflight command failed')
    return p.stdout

def no_placeholder(obj, pattern, spec):
    need(isinstance(obj,str) and re.fullmatch(pattern,obj) is not None,spec)
    return obj

def filesystem_receipt(path):
    need(isinstance(path,Path) and path.is_absolute(),'explicit absolute local receipt required')
    need(path==path.resolve() and path.name=='native-fixture-receipt.json' and
         path.parent.name.startswith('tarkov-private-fixtures-') and
         path.parent.stat().st_uid==os.geteuid() and stat.S_IMODE(path.parent.stat().st_mode)==0o700,
         'explicit private receipt directory required')
    with os.fdopen(os.open(path,os.O_RDONLY|os.O_NOFOLLOW|os.O_NONBLOCK),'rb') as f:
        meta=os.fstat(f.fileno())
        need(stat.S_ISREG(meta.st_mode) and meta.st_uid==os.geteuid()
             and stat.S_IMODE(meta.st_mode)==0o600 and meta.st_size<=MAX_RECEIPT,
             'receipt must be owned and mode 0600')
        return json.loads(f.read(MAX_RECEIPT+1))

def check_receipt(receipt, cwd, callback=run):
    need(__debug__,'private fixture assertions must not be disabled')
    need(isinstance(receipt,dict) and set(receipt)=={'scope','engine_id','source','image','workspace','scratch'} and
         receipt['scope']=='tarkovstats-synthetic-on-private-amd64-v1','explicit private fixture scope required')
    revision=no_placeholder(receipt['source'],r'[a-f0-9]{40}','invalid exact source')
    image=no_placeholder(receipt['image'],r'sha256:[a-f0-9]{64}','immutable fixture image required')
    engine=no_placeholder(receipt['engine_id'],r'[A-Za-z0-9:_-]{16,128}','invalid exact private daemon ID')
    workspace = Path(no_placeholder(receipt['workspace'],r'/[A-Za-z0-9_./ -]+','invalid workspace path'))
    scratch = Path(no_placeholder(receipt['scratch'],r'/[A-Za-z0-9_./ -]+','invalid scratch path'))
    need(workspace==workspace.resolve()==cwd and scratch==scratch.resolve()
         and scratch.parent!=scratch and scratch!=workspace and workspace not in scratch.parents
         and scratch not in workspace.parents and scratch.stat().st_uid==os.geteuid()
         and stat.S_IMODE(scratch.stat().st_mode)==0o700 and scratch.is_dir()
         and scratch.name.startswith('tarkov-private-fixtures-')
         and not str(workspace).startswith(('/opt/tarkovstats','/var/lib/docker','/data/'))
         and not str(scratch).startswith(('/opt/tarkovstats','/var/lib/docker','/data/')),
         'workspace and private synthetic scratch must be distinct approved local paths')
    need(callback(['git','rev-parse','--show-toplevel'],cwd).strip()==str(workspace),'checkout location differs')
    need(callback(['git','rev-parse','--verify','HEAD'],cwd).strip()==revision,'checkout revision differs')
    need(not callback(['git','status','--porcelain','--untracked-files=no'],cwd).strip(),'tracked checkout changes')
    identity = callback(DOCKER+['info','--format','{{.ID}}|{{.OSType}}|{{.Architecture}}'],cwd).strip()
    need(identity in (engine+'|linux|x86_64',engine+'|linux|amd64'),'not the reviewed local linux/amd64 daemon')
    inventories=(('container','ls','--all','--format','{{.Names}}'),
                 ('volume','ls','--format','{{.Name}}'),
                 ('network','ls','--format','{{.Name}}'))
    for command in inventories:
        names=callback(DOCKER+list(command),cwd).splitlines()
        need(not any(PRODUCTION_NAMES.match(name.strip()) for name in names),
             'a production-named resource exists on this daemon')
    actual=callback(DOCKER+['image','inspect','--format',
                    '{{.Id}}|{{index .Config.Labels "org.opencontainers.image.revision"}}|{{.Os}}|{{.Architecture}}',
                    IMAGE_TAG],cwd).strip()
    need(actual == f'{image}|{revision}|linux|amd64','fixture tag is not the reviewed immutable native image')
    return {'source':revision,'image':image,'scratch':str(scratch)}

def private_context():
    # Ignore, rather than adapt to, any CLI redirect to a remote daemon.
    need(not any(os.environ.get(k) for k in ('DOCKER_HOST','DOCKER_CONTEXT','DOCKER_TLS_VERIFY','DOCKER_CERT_PATH')),
         'Docker redirection is not permitted in private fixture mode')
    path=Path(os.environ.get('TARKOVSTATS_PRIVATE_FIXTURE_ATTESTATION',''))
    return check_receipt(filesystem_receipt(path),Path.cwd().resolve())

def fixed_legacy_images(workspace, callback=run):
    # Read the literal immutable pins in the tracked, clean, reviewed wrapper.
    # This applies the same receipt to direct Python and Bash entrypoints.
    wrapper=(workspace/'scripts/smoke-native-compose-rollback.sh').read_text()
    pins=[]
    for field in ('current_manifest','current_config','rollback_manifest','rollback_config'):
        prefix='sha256:' if field.endswith('_config') else ''
        found=re.findall(r'^[ \t]*'+field+'='+prefix+r'([a-f0-9]{64})$',wrapper,re.M)
        need(len(found)==1,'fixed prior fixture pins not available')
        pins.append('sha256:'+found[0])
    caddy=callback(DOCKER+['image','inspect','--format','{{.Id}}',CADDY],workspace).strip()
    pins.append(no_placeholder(caddy,r'sha256:[a-f0-9]{64}','pinned Caddy image must be available'))
    return tuple(pins)

def require_legacy_images(workspace, selected, callback=run):
    need(selected==fixed_legacy_images(workspace,callback),
         'private rollback roles cannot change the approved legacy or Caddy identities')

def docker_environment(root):
    # A new empty config directory cannot inherit stored Docker credentials.
    config=Path(root)/'docker-client'
    config.mkdir(mode=0o700)
    return {'PATH':'/usr/bin:/bin:/usr/local/bin','HOME':'/nonexistent',
            'DOCKER_CONFIG':str(config),'COMPOSE_DISABLE_ENV_FILE':'1','TMPDIR':str(root)}

def empty_project(docker, project):
    for kind,args in (('container',('ls','--all')),('network',('ls',)),('volume',('ls',))):
        result=docker(kind,*args,'--filter',f'label=com.docker.compose.project={project}',
                      '--format','{{.Name}}' if kind=='volume' else '{{.ID}}')
        need(not result.stdout.strip(),'fresh fixture project unexpectedly already exists')

def inspect_owned(docker, kind, name, owner):
    # An inspect failure is not grounds to remove an existing resource.
    label = '{{index .Labels "LABEL"}}' if kind in ('network','volume') else '{{index .Config.Labels "LABEL"}}'
    result = docker(kind,'inspect','--format',label.replace('LABEL',LABEL),name,check=False)
    found = result.stdout.decode().strip() if isinstance(result.stdout,bytes) else result.stdout.strip()
    return result.returncode==0 and found==owner

if __name__=='__main__':
    try:
        need(len(sys.argv)==2 and sys.argv[1] in ('scratch','source','image'),'request one private fixture field')
        print(private_context()[sys.argv[1]])
    except (Rejected,OSError,ValueError,TypeError):
        sys.exit('NU native proof refused: local private fixture receipt, engine or resource preflight failed.')
