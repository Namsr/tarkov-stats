#!/usr/bin/env python3
"""No Docker engine required: exercise fail-closed private receipt and cleanup authorization."""
import contextlib
import json
import os
from pathlib import Path
import tempfile
from types import SimpleNamespace
import unittest
from unittest.mock import patch

import private_fixture_context as guard

class PrivateFixtureTest(unittest.TestCase):
    def setUp(self):
        self.temp=tempfile.TemporaryDirectory()
        self.addCleanup(self.temp.cleanup)
        self.root=Path(self.temp.name)
        self.workspace=self.root/'reviewed-worktree'
        self.workspace.mkdir()
        self.scratch=self.root/'tarkov-private-fixtures-test'
        self.scratch.mkdir(mode=0o700)
        self.engine='fixture-local-engine-0001'
        self.source='2'*40
        self.image='sha256:'+'1'*64
        self.context={'scope':'tarkovstats-synthetic-on-private-amd64-v1','source':self.source,
                      'engine_id':self.engine,'image':self.image,
                      'workspace':str(self.workspace),'scratch':str(self.scratch)}
        self.answers={
            ('rev-parse','--show-toplevel'):str(self.workspace),
            ('rev-parse','--verify','HEAD'):self.source,
            ('status','--porcelain','--untracked-files=no'):'',
            ('info',):self.engine+'|linux|x86_64',
            ('container',):'',('network',):'',('volume',):'',
            ('image',):f'{self.image}|{self.source}|linux|amd64',
        }
    def fake(self,argv,cwd):
        self.assertEqual(cwd,self.workspace)
        if argv[0]=='git':
            return self.answers[tuple(argv[1:])]
        self.assertEqual(argv[:3],guard.DOCKER)
        return self.answers[(argv[3],)]
    def test_exact_local_context(self):
        self.assertEqual(guard.check_receipt(self.context,self.workspace,self.fake),
                         {'image':self.image,'source':self.source,'scratch':str(self.scratch)})
    def test_reject_runtime_without_context(self):
        with patch.dict(os.environ,{'DOCKER_HOST':'tcp://localhost:12345'},clear=True):
            with self.assertRaises(guard.Rejected):
                guard.private_context()
    def test_refuse_wrong_daemon_platform_image_and_source(self):
        for command, answer in ((('info',),'other-local-engine-001|linux|x86_64'),
                                (('info',),self.engine+'|linux|aarch64'),
                                (('image',),f'{self.image}|{"3"*40}|linux|amd64'),
                                (('rev-parse','--verify','HEAD'),'3'*40),
                                (('status','--porcelain','--untracked-files=no'),' M web.file')):
            with self.subTest(command=command,answer=answer),patch.dict(self.answers,{command:answer}):
                with self.assertRaises(guard.Rejected):
                    guard.check_receipt(self.context,self.workspace,self.fake)
    def test_refuse_any_production_resource(self):
        for scope,name in (('container','tarkovstats-web-1'),('volume','players_data'),
                           ('volume','tarkovstats_players_data'),('network','tarkovstats_default')):
            with self.subTest(scope=scope),patch.dict(self.answers,{(scope,):name+'\n'}):
                with self.assertRaises(guard.Rejected):
                    guard.check_receipt(self.context,self.workspace,self.fake)
    def test_receipt_private_and_literal_path(self):
        file=self.scratch/'native-fixture-receipt.json'
        file.write_text(json.dumps(self.context))
        file.chmod(0o600)
        self.assertEqual(guard.filesystem_receipt(file),self.context)
        file.chmod(0o644)
        with self.assertRaises(guard.Rejected):
            guard.filesystem_receipt(file)
        symlink=file.with_name('linked.json')
        symlink.symlink_to(file)
        with self.assertRaises(guard.Rejected):
            guard.filesystem_receipt(symlink)
    def test_refuse_fifo_without_blocking(self):
        marker=self.scratch/'native-fixture-receipt.json'
        os.mkfifo(marker,mode=0o600)
        with self.assertRaises(guard.Rejected):
            guard.filesystem_receipt(marker)

    def test_direct_fixture_ids_must_match_known_wrapper_pins(self):
        repo=Path(__file__).resolve().parents[1]
        caddy='sha256:'+'5'*64
        def fake(argv,cwd):
            self.assertEqual(cwd,repo)
            self.assertEqual(argv[:5],guard.DOCKER+['image','inspect'])
            self.assertEqual(argv[-1],guard.CADDY)
            return caddy+'\n'
        approved=guard.fixed_legacy_images(repo,fake)
        self.assertEqual(len(set(approved)),5)
        self.assertEqual(approved[-1],caddy)
        guard.require_legacy_images(repo,approved,fake)
        for i in range(len(approved)):
            wrong=tuple('sha256:'+'0'*64 if i==j else value for j,value in enumerate(approved))
            with self.subTest(role_index=i),self.assertRaises(guard.Rejected):
                guard.require_legacy_images(repo,wrong,fake)

    def test_cleanup_refuses_mismatched_labels(self):
        self.assertTrue(guard.inspect_owned(lambda *a,**k:SimpleNamespace(returncode=0,stdout='true-owner\n'),
                                           'container','random-project-service','true-owner'))
        self.assertFalse(guard.inspect_owned(lambda *a,**k:SimpleNamespace(returncode=0,stdout='foreign-owner\n'),
                                            'network','random-project-net','true-owner'))
        self.assertFalse(guard.inspect_owned(lambda *a,**k:SimpleNamespace(returncode=1,stdout='true-owner\n'),
                                            'volume','random-project-db','true-owner'))

if __name__=='__main__':
    unittest.main()
