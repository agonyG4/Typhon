#!/usr/bin/env python3
"""Run the P39 release qualification using an already built test binary."""
import argparse
import os
import sys
import subprocess
import pathlib
import time
import hashlib
import json

parser = argparse.ArgumentParser(description=__doc__)
parser.add_argument("binary", type=pathlib.Path, help="Exact release test executable printed by Cargo")
parser.add_argument("--log-dir", type=pathlib.Path, required=True, help="Fresh directory for logs")
args = parser.parse_args()
b = str(args.binary.resolve(strict=True))
args.log_dir.mkdir(parents=True, exist_ok=True)
if any(args.log_dir.iterdir()):
    parser.error("log-dir must be empty to prevent mixing samples from different runs")
# Record provenance before any tests; no checkout or changes to the live session.
with open(b, "rb") as executable:
    digest = hashlib.file_digest(executable, "sha256").hexdigest()
metadata = {
    "binary": b,
    "sha256": digest,
    "head": subprocess.check_output(["git", "rev-parse", "HEAD"], text=True).strip(),
    "dirty": subprocess.check_output(["git", "status", "--porcelain"], text=True).splitlines(),
    "cpu_pressure_before": pathlib.Path("/proc/pressure/cpu").read_text(),
    "memory_pressure_before": pathlib.Path("/proc/pressure/memory").read_text(),
}
(args.log_dir / "manifest.json").write_text(json.dumps(metadata, indent=2) + "\n")
base={k:v for k,v in os.environ.items() if not k.startswith('TYPHON_EFFECT_')}
base.update(TYPHON_EFFECT_PROFILE='off',TYPHON_EFFECT_GPU_TIMING='1',TYPHON_EFFECT_GPU_COST_MODEL='0')
cost={'TYPHON_EFFECT_GPU_COST_MODEL':'1','TYPHON_EFFECT_CAPTURE_AWARE_ADMISSION_COST':'1'}
physical={'TYPHON_EFFECT_GPU_COST_MODEL':'1','TYPHON_EFFECT_COST_PHYSICAL_FORMATS':'1','TYPHON_EFFECT_CAPTURE_AWARE_ADMISSION_COST':'0','TYPHON_EFFECT_ADAPTIVE_CAPTURE_COST':'0','TYPHON_EFFECT_REGIONAL_REPLAY_CAPTURE':'0'}
combined={k:'1' for k in ['TYPHON_EFFECT_GPU_COST_MODEL','TYPHON_EFFECT_COST_PHYSICAL_FORMATS','TYPHON_EFFECT_GPU_AWARE_RESIDENCY','TYPHON_EFFECT_OPPORTUNITY_GPU_RESIDENCY','TYPHON_EFFECT_PHYSICAL_PLAN_MEMO','TYPHON_EFFECT_UNIFIED_PHYSICAL_PLAN','TYPHON_EFFECT_SHARED_CAPTURE_DEDUP','TYPHON_EFFECT_SHARED_BLUR_DEDUP','TYPHON_EFFECT_WHOLE_CHAIN_DEDUP','TYPHON_EFFECT_ADAPTIVE_GRAPH_RESOURCES','TYPHON_EFFECT_SELECTIVE_RESOURCE_ADMISSION','TYPHON_EFFECT_INCREMENTAL_RESOURCE_ADMISSION','TYPHON_EFFECT_ADAPTIVE_ADMISSION_COST','TYPHON_EFFECT_OPPORTUNITY_ADMISSION_COST','TYPHON_EFFECT_CAPTURE_AWARE_ADMISSION_COST','TYPHON_EFFECT_PRESSURE_AWARE_ADMISSION','TYPHON_EFFECT_RESIDENCY_AWARE_ADMISSION','TYPHON_EFFECT_GRAPH_EVICTION_FORECAST','TYPHON_EFFECT_COST_AWARE_EVICTION','TYPHON_EFFECT_POLICY_RESIDENCY_FORECAST']}
combined['TYPHON_EFFECT_GPU_SAMPLE_INTERVAL']='4'
# For the combined A/B keep the baseline flags from the original matrix;
# enable P34-P38 via startup resolver for the second matrix. P20/P38
# interaction intentionally refuses policy prediction where P20 is active.
cases=[]
for i,interval in enumerate([1,4,4,1]):
 cases.append((f'P34-{i}-{interval}','qualify_physical_gpu_cost_sampling_headless',physical|{'TYPHON_EFFECT_GPU_SAMPLE_INTERVAL':str(interval)}))
cases += [
 ('P20','benchmark_gpu_residency_headless',{}),
 ('P35','benchmark_opportunity_gpu_residency_headless',{}),
 ('P23','benchmark_incremental_sharing_plan_headless',{}),
 ('P36','benchmark_unified_physical_plan_headless',{}),
 ('P26','benchmark_capture_aware_admission_cost_headless',cost),
 ('P37','benchmark_opportunity_admission_cost_headless',cost),
 ('P38','benchmark_policy_residency_forecast_headless',cost),
 ('combined-reference','qualify_render_graph_release_profiles',cost),
 ('combined-revised','qualify_render_graph_release_profiles',combined),
 ('qualified','render_graph_audit_qualified_profile',{'TYPHON_EFFECT_GPU_COST_MODEL':'0'}),
 ('positive-P35','gpu_residency_real_gl_prefers_completed_texture',{}),
]
failed=[]
for name,test,extra in cases:
 p=args.log_dir / (name + '.log')
 start=time.monotonic()
 with p.open('w') as f:
  result=subprocess.run([b,test,'--ignored','--nocapture','--test-threads=1'],env=base|extra,stdout=f,stderr=subprocess.STDOUT)
 s=p.read_text()
 ok=result.returncode==0 and 'test result: ok.' in s and '0 passed;' not in s
 print(name,round(time.monotonic()-start,2),'PASS' if ok else 'FAIL',flush=True)
 if not ok:
  failed.append(name)
  print('\n'.join(s.splitlines()[-12:]),flush=True)
metadata["cpu_pressure_after"] = pathlib.Path("/proc/pressure/cpu").read_text()
metadata["memory_pressure_after"] = pathlib.Path("/proc/pressure/memory").read_text()
metadata["failed"] = failed
(args.log_dir / "manifest.json").write_text(json.dumps(metadata, indent=2) + "\n")
print('failed',failed,flush=True)
sys.exit(bool(failed))
