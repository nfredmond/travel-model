"""Same-input actual ActivitySim 1.6.0 trip timing workflow fixtures.

Run from root with reference/upstream/activitysim/.venv/Scripts/python.exe
reference/activitysim/build_trip_timing_fixtures.py --out fixtures/trip_timing

Inputs are synthetic test tours/trips and skims. ARC specifications and
preprocessors are copied unchanged. This script writes only its output tree.
It never edits upstream sources and never supplies regional parameters.
"""
from __future__ import annotations
import argparse
from contextlib import contextmanager
import hashlib
import importlib
import json
from pathlib import Path
import shutil
import subprocess
from types import SimpleNamespace
import activitysim
import numpy as np
import pandas as pd
import yaml
from activitysim.core import logit, workflow
from activitysim.core.skim_dictionary import SkimDict

ROOT=Path(__file__).resolve().parents[2]
UPSTREAM=ROOT/'reference/upstream/activitysim'
ARC=UPSTREAM/'activitysim/examples/prototype_arc/configs'
PIN='8ca6741c83e44e70fbfe718cb91066dece989805'
scheduling=importlib.import_module('activitysim.abm.models.trip_scheduling_choice')
departure=importlib.import_module('activitysim.abm.models.trip_departure_choice')

def write_json(path,data):
    def encode(v):
        if isinstance(v,float): return repr(v)
        if isinstance(v,dict): return {k:encode(x) for k,x in v.items()}
        if isinstance(v,list): return [encode(x) for x in v]
        return v
    path.write_text(json.dumps(encode(data),indent=2,allow_nan=False)+'\n',encoding='utf-8')

def write_yaml(path,data): path.write_text(yaml.safe_dump(data,sort_keys=False),encoding='utf-8')

def tables(variant):
    n=24
    i=np.arange(n)
    tours=pd.DataFrame({'person_id':500+i,'household_id':100+i,'origin':11+(i%3),
        'destination':11+((i+1)%3),'start':2+i%18,'end':6+i%18+i%11,
        'duration':4+i%11,'tour_type':np.array(['work','school','shopping','eatout','othmaint','othdiscr','social','escort'])[i%8]},
        index=pd.Index(2000+((i*7)%n)*11,name='tour_id'))
    # A zero-duration tour with stops exercises singleton alternatives.
    tours.iloc[5,tours.columns.get_loc('duration')]=0
    tours['end']=tours.start+tours.duration
    persons=pd.DataFrame({'ptype':1+i%8},index=pd.Index(500+i,name='person_id'))
    rows=[]
    for j,(tid,tour) in enumerate(tours.iterrows()):
        for outbound,count in [(True,1+j%4),(False,1+(j//4)%4)]:
            if variant=='direct': count=1
            if variant=='one_side': count=1 if not outbound else count
            for num in range(1,count+1):
                rows.append({'trip_id':tid*10+(num if outbound else num+4),'tour_id':tid,
                    'person_id':int(tour.person_id),'household_id':int(tour.household_id),
                    'trip_num':num,'trip_count':count,'outbound':outbound,
                    'origin':11+(num+j)%3,'destination':11+(num+j+1)%3,
                    'purpose':['work','school','shopping','eatout','othmaint','othdiscr','social','escort'][(num+j)%8]})
    trips=pd.DataFrame(rows).set_index('trip_id').iloc[::-1]
    if variant=='sorted': tours=tours.sort_index();trips=trips.sort_index()
    if variant=='empty': tours=tours.iloc[:0];trips=trips.iloc[:0]
    if variant=='negative': tours['duration']=-1
    if variant=='float_duration': tours['duration']=tours.duration.astype(float)+.75
    return {'tours':tours,'trips':trips,'persons':persons}

def skims(state):
    keys=[('SOV_FREE_DISTANCE','MD'),('SOV_FREE_TIME','MD')]
    a=np.arange(9).reshape(3,3)
    matrices={'SOV_FREE_DISTANCE__MD':(.25+a/2).astype(np.float32),
              'SOV_FREE_TIME__MD':(5+a*7).astype(np.float32)}
    info=SimpleNamespace(omx_shape=(3,3),dtype_name='float32',offset_map=np.array([11,12,13]),block_offsets={key:i for i,key in enumerate(keys)})
    skim=SkimDict(state,'taz',info,np.stack(list(matrices.values())))
    state.set('skim_dict',skim)
    return skim,matrices

@contextmanager
def capture():
    original_probs,original_choices,original_eet=logit.utils_to_probs,logit.make_choices,logit.make_choices_utility_based
    batches=[]
    def probs(state,utilities,*args,**kwargs):
        # utils_to_probs subtracts row maxima IN PLACE. Capture raw utilities
        # before the call, so Rust and Python compare the same quantity.
        raw=utilities.to_numpy().copy().reshape(-1).tolist()
        result=original_probs(state,utilities,*args,**kwargs)
        batches.append({'ids':utilities.index.tolist(),'utilities':raw,
                        'probabilities':result.to_numpy().reshape(-1).tolist()})
        return result
    def choices(*args,**kwargs):
        result=original_choices(*args,**kwargs)
        batches[-1].update(uniforms=result[1].tolist(),choices=result[0].astype(int).tolist())
        return result
    def eet(state,utilities,*args,**kwargs):
        result=original_eet(state,utilities,*args,**kwargs)
        batches.append({'ids':utilities.index.tolist(),'utilities':utilities.to_numpy().reshape(-1).tolist(),
                        'probabilities':[],'uniforms':result[1].tolist(),'choices':result[0].astype(int).tolist()})
        return result
    logit.utils_to_probs,logit.make_choices,logit.make_choices_utility_based=probs,choices,eet
    try: yield batches
    finally: logit.utils_to_probs,logit.make_choices,logit.make_choices_utility_based=original_probs,original_choices,original_eet

def run_case(out,name,seed,variant):
    folder=out/name
    for sub in ['configs','data','output']: (folder/sub).mkdir(parents=True,exist_ok=True)
    cfg=folder/'configs'
    write_yaml(cfg/'settings.yaml',{'rng_base_seed':seed,'sharrow':False,'models':[],
        'chunk_size':0,'chunk_training_mode':'explicit' if variant in ['chunk','chunk_fraction','chunk_eet'] else 'disabled',
        'skip_failed_choices':variant=='skip_enabled','use_explicit_error_terms':variant in ['eet','chunk_eet']})
    write_yaml(cfg/'network_los.yaml',{'zone_system':1,'skim_time_periods':{
        'time_window':1440,'period_minutes':30,'periods':[0,48],'labels':['MD']}})
    for base in ['trip_scheduling_choice','trip_departure_choice']:
        for suffix in ['.yaml','.csv','_preprocessor.csv']: shutil.copyfile(ARC/(base+suffix),cfg/(base+suffix))
    if variant in ['chunk','chunk_fraction','chunk_eet']:
        settings=yaml.safe_load((cfg/'trip_scheduling_choice.yaml').read_text())
        settings['explicit_chunk']=.22 if variant=='chunk_fraction' else 5
        write_yaml(cfg/'trip_scheduling_choice.yaml',settings)
    if variant=='nl_ignored':
        settings=yaml.safe_load((cfg/'trip_scheduling_choice.yaml').read_text())
        settings.update(LOGIT_TYPE='NL',NESTS={'name':'root','coefficient':1.,'alternatives':['stage_one']})
        write_yaml(cfg/'trip_scheduling_choice.yaml',settings)
    if variant=='bad_segment':
        spec=pd.read_csv(cfg/'trip_scheduling_choice.csv',comment='#');spec['stage_one']=0
        spec.to_csv(cfg/'trip_scheduling_choice.csv',index=False)
    if variant=='unknown':
        settings=yaml.safe_load((cfg/'trip_scheduling_choice.yaml').read_text());settings['NOT_A_SETTING']=1
        write_yaml(cfg/'trip_scheduling_choice.yaml',settings)
    if variant=='departure_bad_segment':
        spec=pd.read_csv(cfg/'trip_departure_choice.csv',comment='#');spec['inbound']=0
        spec.to_csv(cfg/'trip_departure_choice.csv',index=False)
    if variant=='departure_unknown':
        settings=yaml.safe_load((cfg/'trip_departure_choice.yaml').read_text());settings['NOT_A_SETTING']=1
        write_yaml(cfg/'trip_departure_choice.yaml',settings)
    if variant in ['bad_utilities','departure_bad_utilities']:
        file=cfg/('trip_departure_choice.csv' if variant.startswith('departure_') else 'trip_scheduling_choice.csv')
        columns=['Description','Expression','outbound','inbound'] if variant.startswith('departure_') else ['Description','Expression','stage_one']
        pd.DataFrame([['NaN error control','@np.nan',*([1.,1.] if variant.startswith('departure_') else [1.])]],columns=columns).to_csv(file,index=False)
    if variant=='preprocessors':
        settings=yaml.safe_load((cfg/'trip_scheduling_choice.yaml').read_text())
        original=settings['preprocessor']
        pd.DataFrame([['extra chooser column','extra_duration','df.duration + 2']],columns=['Description','Target','Expression']).to_csv(cfg/'extra_chooser.csv',index=False)
        settings['preprocessor']=[original,{'SPEC':'extra_chooser','DF':'tours'}]
        settings['annotate_tours']={'SPEC':'extra_tours','DF':'tours'}
        settings['annotate_trips']={'SPEC':'extra_trips','DF':'trips','TABLES':['tours']}
        pd.DataFrame([['duration check','timing_total','df.main_leg_duration + df.inbound_duration + df.outbound_duration']],columns=['Description','Target','Expression']).to_csv(cfg/'extra_tours.csv',index=False)
        pd.DataFrame([['main duration on trips','tour_main','reindex(tours.main_leg_duration, df.tour_id)']],columns=['Description','Target','Expression']).to_csv(cfg/'extra_trips.csv',index=False)
        spec=pd.read_csv(cfg/'trip_scheduling_choice.csv',comment='#')
        spec.loc[len(spec)]=['synthetic extension','@df.extra_duration',.001]
        spec.to_csv(cfg/'trip_scheduling_choice.csv',index=False)
        write_yaml(cfg/'trip_scheduling_choice.yaml',settings)
        settings=yaml.safe_load((cfg/'trip_departure_choice.yaml').read_text());settings['CONSTANTS']={'adjustment':.5}
        settings['alts_preprocessor']={'SPEC':'extra_alts','DF':'alternatives'}
        pd.DataFrame([['extra alternative column','stop_copy','df.stop_time_duration * 2']],columns=['Description','Target','Expression']).to_csv(cfg/'extra_alts.csv',index=False)
        write_yaml(cfg/'trip_departure_choice.yaml',settings)
        spec=pd.read_csv(cfg/'trip_departure_choice.csv',comment='#')
        spec.loc[len(spec)]=['synthetic extension','@df.stop_copy',.001,.001]
        spec.to_csv(cfg/'trip_departure_choice.csv',index=False)
        pre=pd.read_csv(cfg/'trip_departure_choice_preprocessor.csv')
        pre.loc[len(pre)]=['constant in chooser preprocessor','tripFFT','tripFFT + adjustment']
        pre.to_csv(cfg/'trip_departure_choice_preprocessor.csv',index=False)
    inputs=tables(variant)
    state=workflow.State.make_default(folder)
    state.rng().set_base_seed(seed)
    for key,frame in inputs.items():state.add_table(key,frame.copy());frame.to_parquet(folder/f'input_{key}.parquet')
    state.rng().add_channel('tours',inputs['tours']);state.rng().add_channel('trips',inputs['trips'])
    skim,matrices=skims(state)
    write_json(folder/'skims.json',{key:v.reshape(-1).tolist() for key,v in matrices.items()})
    result={'seed':seed,'variant':variant,'specification':'prototype_arc with labeled synthetic extension' if variant=='preprocessors' else 'prototype_arc; named error cases alter invalid inputs/specifications'}
    for step,mod in [('trip_scheduling_choice',scheduling),('trip_departure_choice',departure)]:
        record={};result[step]=record
        try:
            state.rng().begin_step(step)
            with capture() as batches:
                if step=='trip_scheduling_choice':
                    mod.trip_scheduling_choice(state,inputs['trips'].copy(),inputs['tours'].copy(),skim)
                else:
                    trips=state.get_dataframe('trips').copy()
                    tours=state.get_dataframe('tours')
                    merged=trips.join(tours,on='tour_id',rsuffix='_tour')
                    merged=merged.drop(columns=[c for c in merged if c.endswith('_tour')])
                    merged.to_parquet(folder/'input_trips_merged.parquet')
                    mod.trip_departure_choice(state,trips,merged,skim)
            target='tours' if step=='trip_scheduling_choice' else 'trips'
            output=state.get_dataframe(target)
            output.to_parquet(folder/f'expected_{target}.parquet')
            record.update(status='ok',batches=batches,ids=output.index.tolist(),columns=output.columns.tolist(),dtypes={c:str(output[c].dtype) for c in output})
            probe=inputs['tours'] if step=='trip_scheduling_choice' else mod.get_tour_legs(inputs['trips'])
            record['probe_ids']=probe.index.tolist()
            record['probe']=state.rng().random_for_df(probe,n=2).reshape(-1).tolist()
            state.rng().end_step(step)
        except Exception as exc:
            record.update(status='error',error_type=type(exc).__name__,error=str(exc))
            break
    write_json(folder/'expected.json',result)
    return {key:record['status'] for key,record in result.items() if isinstance(record,dict)}

def main():
    parser=argparse.ArgumentParser();parser.add_argument('--out',type=Path,default=ROOT/'fixtures/trip_timing');args=parser.parse_args()
    pin=subprocess.check_output(['git','-C',str(UPSTREAM),'rev-parse','HEAD'],text=True).strip()
    assert pin==PIN and activitysim.__version__=='1.6.0',(pin,activitysim.__version__)
    assert Path(activitysim.__file__).resolve().is_relative_to(UPSTREAM.resolve()),activitysim.__file__
    subprocess.run(['git','-C',str(UPSTREAM),'diff','--quiet','HEAD'],check=True)
    cases=[('arc0',0,'base'),('arc1',1,'base'),('eet0',0,'eet'),('eet1',1,'eet'),
        ('direct',0,'direct'),('one_side',1,'one_side'),('sorted',0,'sorted'),('chunk',0,'chunk'),
        ('nl_ignored',0,'nl_ignored'),('float_duration',0,'float_duration'),
        ('chunk_fraction',1,'chunk_fraction'),('chunk_eet',1,'chunk_eet'),('skip_enabled',0,'skip_enabled'),('preprocessors',1,'preprocessors'),
        ('empty',0,'empty'),('negative',0,'negative'),('bad_segment',0,'bad_segment'),('unknown',0,'unknown'),
        ('departure_bad_segment',0,'departure_bad_segment'),('departure_unknown',0,'departure_unknown'),
        ('bad_utilities',0,'bad_utilities'),('departure_bad_utilities',0,'departure_bad_utilities')]
    manifest={'source':'ActivitySim 1.6.0','commit':pin,'synthetic_inputs':True,'specs':'prototype_arc unchanged except labeled synthetic preprocessor extensions and error/setting cases',
        'cases':{name:run_case(args.out.resolve(),name,seed,variant) for name,seed,variant in cases},
        'sources':{str(path.relative_to(UPSTREAM)):hashlib.sha256(path.read_bytes()).hexdigest() for path in [
            UPSTREAM/'activitysim/abm/models/trip_scheduling_choice.py',UPSTREAM/'activitysim/abm/models/trip_departure_choice.py',
            *[ARC/(base+suffix) for base in ['trip_scheduling_choice','trip_departure_choice'] for suffix in ['.csv','.yaml','_preprocessor.csv']]]}}
    write_json(args.out/'manifest.json',manifest)
    print(json.dumps(manifest['cases'],indent=2))
    for name,_,variant in cases:
        expected='error' if variant in ['empty','negative','bad_segment','unknown','bad_utilities'] else 'ok'
        assert manifest['cases'][name]['trip_scheduling_choice']==expected,(name,manifest['cases'][name])
        if expected=='ok':assert manifest['cases'][name]['trip_departure_choice']==('error' if variant in ['departure_bad_segment','departure_unknown'] else 'ok'),(name,manifest['cases'][name])

if __name__=='__main__':main()
