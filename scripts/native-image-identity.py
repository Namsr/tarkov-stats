#!/usr/bin/env python3
"""Read Docker/OCI save artifacts; never start images or extract arbitrary paths."""
import argparse,hashlib,io,json,pathlib,re,tarfile
p=argparse.ArgumentParser()
p.add_argument('archive',type=pathlib.Path)
p.add_argument('--revision',required=True)
p.add_argument('--image-id')
p.add_argument('--archive-sha',required=True)
p.add_argument('--extract',type=pathlib.Path,help='only the Rust binaries and musl loader')
a=p.parse_args()
assert re.fullmatch('[0-9a-f]{40}',a.revision)
def digest(b):return 'sha256:'+hashlib.sha256(b).hexdigest()
with a.archive.open('rb') as f:actual='sha256:'+hashlib.file_digest(f,'sha256').hexdigest()
assert actual==a.archive_sha,(actual,a.archive_sha)
buf={}; manifest=index=None
with tarfile.open(a.archive,mode='r|*') as tar:
 for item in tar:
  name=item.name.removeprefix('./')
  if not item.isfile() or item.size>1024*1024:continue
  if name=='index.json': index=json.load(tar.extractfile(item)); continue
  if name=='manifest.json':
   manifest=json.load(tar.extractfile(item)); continue
  if re.fullmatch(r'(?:blobs/sha256/)?[0-9a-f]{64}(?:\.json)?',name):
   raw=tar.extractfile(item).read()
   if raw.startswith(b'{'):buf[name]=raw
assert isinstance(manifest,list) and len(manifest)==1, 'expected a one-image docker save'
record=manifest[0]
raw=buf[record['Config']]
config_digest=digest(raw); config=json.loads(raw); box=config['config']; labels=box.get('Labels') or {}
assert isinstance(index,dict) and len(index.get('manifests',[]))==1, 'expected single OCI manifest'
descriptor=index['manifests'][0]
image=descriptor['digest']
manifest_bytes=buf['blobs/sha256/'+image.split(':',1)[1]]
assert digest(manifest_bytes)==image and len(manifest_bytes)==descriptor['size']
oci=json.loads(manifest_bytes)
assert oci['config']['digest']==config_digest and oci['config']['size']==len(raw)
assert image==(a.image_id or image),[image,a.image_id]

assert labels['org.opencontainers.image.revision']==a.revision
assert config['architecture']=='amd64' and config['os']=='linux'
print(json.dumps(dict(archive_sha256=actual,image_id=image,config_digest=config_digest,revision=a.revision,architecture=config['architecture'],axis_label=labels.get('org.tarkovstats.rust-axis-statistics'),entrypoint=box.get('Entrypoint'),cmd=box.get('Cmd')),sort_keys=True),flush=True)
if a.extract is not None:
 a.extract.mkdir(mode=0o700,parents=False,exist_ok=True)
 wanted={'app/bin/tarkov-backend':'tarkov-backend','app/tarkov-backend':'tarkov-backend','app/rust/backend/target/release/tarkov-backend':'tarkov-backend','app/bin/tarkov-cohort-worker':'tarkov-cohort-worker','app/tarkov-cohort-worker':'tarkov-cohort-worker','app/rust/cohort-worker/target/release/tarkov-cohort-worker':'tarkov-cohort-worker','lib/ld-musl-x86_64.so.1':'ld-musl-x86_64.so.1','lib/libc.musl-x86_64.so.1':'libc.musl-x86_64.so.1'}
 found={}
 layers=record['Layers']
 # An outer gzip permits one forward pass. Use Docker layer order when deciding
 # which approved path wins, rather than the save tar's physical entry order.
 with tarfile.open(a.archive,mode='r|*') as tar:
  for item in tar:
   name=item.name.removeprefix('./')
   if name not in layers or not item.isfile():continue
   n=layers.index(name)
   with tarfile.open(fileobj=tar.extractfile(item),mode='r|*') as layer:
    for m in layer:
     normalized=m.name.removeprefix('./')
     if normalized not in wanted or not m.isfile():continue
     filename=wanted[normalized]
     if filename in found and found[filename][0]>=n: continue
     assert m.size<=100*1024*1024,filename
     raw=layer.extractfile(m).read()
     target=a.extract/filename
     assert not target.is_symlink()
     target.write_bytes(raw); target.chmod(0o500)
     found[filename]=(n,digest(raw),normalized)
 assert 'tarkov-backend' in found and 'tarkov-cohort-worker' in found, 'Rust entrypoints missing'
 if 'ld-musl-x86_64.so.1' not in found and 'libc.musl-x86_64.so.1' in found:
  link=a.extract/'ld-musl-x86_64.so.1'
  if not link.exists():link.symlink_to('libc.musl-x86_64.so.1')
 print(json.dumps(found,sort_keys=True),flush=True)
