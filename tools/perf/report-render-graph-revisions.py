#!/usr/bin/env python3
"""Summarize P39 logs; reject incomplete or invalid GPU observations."""
import collections, math, pathlib, re, statistics, sys
root=pathlib.Path(sys.argv[1])
def read(name,prefix):
 s=(root/(name+'.log')).read_text()
 assert 'test result: ok.' in s,name
 f={};t={};r={}
 for line in s.splitlines():
  d=dict(re.findall(r'(\w+)=([^\s]+)',line))
  if prefix+' frame=' in line:
   i=int(d['frame']);assert i not in f;f[i]=d
  elif d.get('event')=='effect_gpu_timing' and d.get('scope_role')=='effect_graph' and d.get('frame_id','').isdigit():
   i=int(d['frame_id']);assert i not in t;t[i]=d
  elif 'residency_forecast frame=' in line:r[int(d['frame'])]=d
 assert f and t,(name,len(f),len(t))
 assert all(x['dropped_spans']=='0' and x['disjoint_invalidated_spans']=='0' for x in t.values()),name
 if prefix=='p34_sampling':assert set(t)=={i for i,x in f.items() if x['sampled']=='true'}
 else:assert set(f)<=set(t),name
 return f,t,r
def pct(v):
 v=sorted(v)
 return '/'.join(f'{x/1000:.3f}' for x in [statistics.median(v),v[math.ceil(len(v)*.95)-1]])
def report(name,prefix,keys):
 f,t,r=read(name,prefix)
 groups=collections.defaultdict(list)
 for i,x in f.items():
  if x.get('warmup','false')=='false':groups[tuple(x[k] for k in keys)].append(i)
 print(name,'frames',len(f),'GPU records',len(t))
 for k,ids in sorted(groups.items()):
  print(' ',k,len(ids),'host',pct([int(f[i]['host_ns']) for i in ids]),'GPU',pct([int(t[i]['total_ns']) for i in ids if i in t]),end=' ')
  for field in ['preferred','bypassed','opportunities','checked','rejected','cost_bypassed','owner_bytes','passes','acquisitions','compact','peak']:
   if field in f[ids[0]]:
    counts=collections.Counter(f[i][field] for i in ids)
    print(field,dict(counts),end=' ')
  if r:
   j=[i for i in ids if i in r]
   for k in ['alloc','evict']:
    print(k,'exact',sum(r[i]['chosen_'+k]==r[i]['actual_'+k] for i in j),'/',len(j),'abs_err',sum(abs(int(r[i]['chosen_'+k])-int(r[i]['actual_'+k])) for i in j),end=' ')
  print()
for interval in [1,4]:
 f_all=[];t_all=[]
 for i,v in enumerate([1,4,4,1]):
  if v!=interval:continue
  f,t,_=read(f'P34-{i}-{v}','p34_sampling')
  f_all.extend(x for n,x in f.items() if n>16)
  t_all.extend(x for n,x in t.items() if n>16)
 print('P34',interval,'CPU',pct([int(x['host_ns']) for x in f_all]),'GPU sampled',pct([int(x['total_ns']) for x in t_all]),len(f_all),len(t_all),'eligible/predicted',sum(int(x['eligible']) for x in f_all),sum(int(x['predicted']) for x in f_all),'peak',max(int(x['peak']) for x in f_all))
for name,prefix,keys in [
 ('P20','residency_bench',['budget','enabled']),('P35','residency_bench',['budget','enabled']),
 ('P23','sharing_memo_bench',['enabled']),('P36','sharing_memo_bench',['enabled']),
 ('P26','capture_admission_bench',['enabled']),('P37','pressure_admission_bench',['mode']),('P38','pressure_admission_bench',['mode']),
 ('combined-reference','release_profile',['scalar','budget','mode']),('combined-revised','release_profile',['scalar','budget','mode'])]:
 report(name,prefix,keys)
