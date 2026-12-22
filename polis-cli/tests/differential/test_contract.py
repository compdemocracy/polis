import unittest
from run import (differences, census, check_census, has_rust_upstream, route_contracts,
                 route_lines, route_ports, routing_counts, rust_only_checks, serving_matches, RUST_ONLY)

class ComparatorTests(unittest.TestCase):
    def test_exact_route_log_matching_does_not_accept_neighbors(self):
        log = 'GET /api/v3/reports 127.0.0.1:5100 200\nGET /api/v3/reportsSuffix 127.0.0.1:5000 404'
        self.assertEqual(len(route_lines(log, {'path':'/api/v3/reports'})), 1)
    def test_method_scoped_route_counts_only_that_method(self):
        log = '\n'.join(['GET /api/v3/votes 127.0.0.1:5100 200',
                         'POST /api/v3/votes 127.0.0.1:5100 : 127.0.0.1:5000 502 : 200',
                         'POST /api/v3/votes/me 127.0.0.1:5000 200',
                         'HEAD /api/v3/votes 127.0.0.1:5100 200'])
        posts = route_lines(log, {'path':'/api/v3/votes', 'method':'POST'})
        self.assertEqual(posts, ['POST /api/v3/votes 127.0.0.1:5100 : 127.0.0.1:5000 502 : 200'])
        self.assertEqual(routing_counts(posts), {'requests':1,'rust_200':0,'rust_fallbacks':1, 'direct_node_200': 0})
        self.assertEqual(len(route_lines(log, {'path':'/api/v3/votes'})), 3)
    def test_regex_route_log_matching_counts_capability_paths(self):
        log = 'GET /api/v3/xid/generated-xid.csv 127.0.0.1:5100, 127.0.0.1:5000 502, 200\nGET /api/v3/xid/ 127.0.0.1:5000 404'
        self.assertEqual(len(route_lines(log, {'path':'^/api/v3/xid/[^/]+$'})), 1)
    def test_named_location_fallback_is_not_a_rust_success(self):
        counts = routing_counts(['GET /api/v3/reports 127.0.0.1:5100 : 127.0.0.1:5000 502 : 200'])
        self.assertEqual(counts, {'requests':1,'rust_200':0,'rust_fallbacks':1, 'direct_node_200': 0})
    def test_within_group_retry_is_not_a_rust_success(self):
        counts = routing_counts(['GET /api/v3/reports 127.0.0.1:5100, 127.0.0.1:5000 502, 200'])
        self.assertEqual(counts, {'requests':1,'rust_200':0,'rust_fallbacks':1, 'direct_node_200': 0})
    def test_single_rust_response_is_counted_separately_from_node(self):
        counts = routing_counts(['GET /api/v3/reports 127.0.0.1:5100 200', 'GET /api/v3/reports 127.0.0.1:5000 200', 'GET /api/v3/reports 127.0.0.1:5100 403'])
        self.assertEqual(counts, {'requests':3,'rust_200':1,'rust_fallbacks':0, 'direct_node_200': 1})
    def test_writers_service_port_counts_handbacks_sole_serves_and_off_switch_refusal(self):
        vote_hb = 'POST /api/v3/votes 127.0.0.1:5103 : 127.0.0.1:5000 502 : 200'
        comment_hb = 'POST /api/v3/comments 127.0.0.1:5103 : 127.0.0.1:5000 502 : 200'
        vote_ok = 'POST /api/v3/votes 127.0.0.1:5103 200'
        wrong_port_hb = 'POST /api/v3/votes 127.0.0.1:5100 : 127.0.0.1:5000 502 : 200'
        self.assertEqual(
            routing_counts([vote_hb], ports=route_ports('postVotes')),
            {'requests': 1, 'rust_200': 0, 'rust_fallbacks': 1, 'direct_node_200': 0},
        )
        self.assertEqual(
            routing_counts([comment_hb], ports=route_ports('postComments')),
            {'requests': 1, 'rust_200': 0, 'rust_fallbacks': 1, 'direct_node_200': 0},
        )
        self.assertEqual(
            routing_counts([vote_ok], ports=route_ports('postVotes')),
            {'requests': 1, 'rust_200': 1, 'rust_fallbacks': 0, 'direct_node_200': 0},
        )
        # Writer selectors require :5103; read-only selectors require :5100.
        self.assertEqual(
            routing_counts([wrong_port_hb], ports=route_ports('postVotes')),
            {'requests': 1, 'rust_200': 0, 'rust_fallbacks': 0, 'direct_node_200': 0},
        )
        self.assertEqual(
            routing_counts(['GET /api/v3/math/pca2 127.0.0.1:5103 200'], ports=route_ports('pca2')),
            {'requests': 1, 'rust_200': 0, 'rust_fallbacks': 0, 'direct_node_200': 0},
        )
        # Shared-path read+write routes count both :5100 reads and :5103 write hand-backs.
        shared = ['GET /api/v3/votes 127.0.0.1:5100 200', vote_hb]
        self.assertEqual(
            routing_counts(shared, ports=route_ports('votesRead:/api/v3/votes')),
            {'requests': 2, 'rust_200': 1, 'rust_fallbacks': 1, 'direct_node_200': 0},
        )
        # Off-switch Node phase rejects traffic to either Rust port.
        self.assertTrue(has_rust_upstream(vote_hb))
        self.assertTrue(has_rust_upstream('GET /api/v3/math/pca2 127.0.0.1:5100 200'))
        self.assertFalse(has_rust_upstream('POST /api/v3/votes 127.0.0.1:5000 200'))
    def test_unlisted_writes_require_node_alone_and_success(self):
        from harness import load_routes
        routes = load_routes()
        for name, count in [('postVotes', 2), ('postComments', 1)]:
            with self.subTest(route=name):
                contract = routes[name]
                prefix = f"POST {contract['path']} 127.0.0.1:"
                good = [prefix + '5000 200'] * count
                self.assertTrue(serving_matches(routing_counts(good), contract))
                for other in ['5103 200', '5000 500', '5103 : 127.0.0.1:5000 502 : 200']:
                    self.assertFalse(serving_matches(routing_counts(good[:-1] + [prefix + other]), contract))
    def test_object_order_only_is_ignored(self):
        self.assertEqual(differences({'a':1,'b':2},{'b':2,'a':1}),[])
    def test_nested_mutation_is_not_masked(self):
        self.assertEqual(differences({'data':{'created':1}},{'data':{'created':2}}),['$.data.created'])
    def test_array_order_matters(self):
        self.assertTrue(differences([1,2],[2,1]))
    def test_boolean_is_not_integer(self):
        self.assertTrue(differences(True,1))
    def test_missing_fields_and_exit_matter(self):
        self.assertTrue(differences({'exit':0,'data':None},{'exit':1}))
    def test_new_command_without_scenario_fails(self):
        with self.assertRaises(RuntimeError):check_census({'vote':True,'new':True},[{'command':'vote'}])
    def test_duplicate_case_fails(self):
        with self.assertRaises(RuntimeError):check_census({'vote':True},[{'command':'vote'},{'command':'vote'}])
    def test_parent_command_and_unavailable_leaf_are_included(self):
        nodes=census({'command':'polis','implemented':False,'commands':[
            {'command':'polis vote','implemented':True,'commands':[
                {'command':'polis vote cast','implemented':False,'commands':[]}]}]})
        self.assertEqual(nodes,{'vote':True,'vote cast':False})


class RoutingContractTests(unittest.TestCase):
    def test_selector_total_cannot_hide_failure_of_one_path(self):
        path_contracts = [dict(path=path, minimum_rust_successes=1,
                               expected_requests=2, expected_node_handoffs=1)
                          for path in ['/api/v3/votes', '/api/v3/votes/me']]
        routes = {'votesRead': dict(path='^/api/v3/votes(/me)?$',
                  minimum_rust_successes=2, expected_requests=4,
                  expected_node_handoffs=2, paths=path_contracts)}
        # The selector total is correct, but both successes came from one path.
        log = '\n'.join([
            'GET /api/v3/votes 127.0.0.1:5100 200',
            'GET /api/v3/votes 127.0.0.1:5100 200',
            'GET /api/v3/votes/me 127.0.0.1:5100 : 127.0.0.1:5000 502 : 200',
            'GET /api/v3/votes/me 127.0.0.1:5100 : 127.0.0.1:5000 502 : 200',
            'GET /api/v3/votes/meSuffix 127.0.0.1:5100 200'])
        checks = {name: serving_matches(routing_counts(route_lines(log, contract)), contract)
                  for name, contract in route_contracts(routes)}
        self.assertEqual(checks, {'votesRead': True, 'votesRead:/api/v3/votes': False,
                                 'votesRead:/api/v3/votes/me': False})

    def test_scoped_handoff_cannot_hide_lost_success_or_an_extra_fallback(self):
        contract={'minimum_rust_successes':2,'expected_node_handoffs':1,'expected_requests':3}
        self.assertTrue(serving_matches({'rust_200':2,'rust_fallbacks':1,'requests':3},contract))
        for counts in [{'rust_200':1,'rust_fallbacks':2,'requests':3},
                       {'rust_200':2,'rust_fallbacks':2,'requests':4},
                       {'rust_200':2,'rust_fallbacks':1,'requests':4}]:
            self.assertFalse(serving_matches(counts,contract))
    def test_rust_only_requires_the_exact_clean_refusal(self):
        contract=RUST_ONLY['owner-list'];row={'contract':'owner-list'}
        node={'exit':8,'json':{'ok':False,'data':None,'error':{'code':contract['node_code'],'message':contract['node_message']}},'artifacts':{}}
        rust={'exit':0,'json':{'ok':True,'error':None,'data':{}},'artifacts':{}}
        self.assertTrue(all(rust_only_checks(row,node,rust).values()))
        import copy
        for key,value in [('exit',6),('code','operation_failed'),('message','opaque')]:
            bad=copy.deepcopy(node)
            if key=='exit':bad[key]=value
            else:bad['json']['error'][key]=value
            self.assertFalse(all(rust_only_checks(row,bad,rust).values()))
        self.assertFalse(all(rust_only_checks(row,node,node).values()))
    def test_unknown_rust_only_contract_cannot_bypass_comparison(self):
        with self.assertRaises(KeyError):rust_only_checks({'contract':'unknown'}, {}, {})

class ReadComparisonTests(unittest.TestCase):
    def fixture(self):
        from reads import read_cases
        return {row['name']: dict(status=200, content_type=row['content_type'],
                                 body=b'' if row['method'] == 'HEAD' else b'generated')
                for row in read_cases()}

    def test_body_status_and_type_changes_fail(self):
        import copy
        from reads import compare_reads
        node = self.fixture()
        self.assertTrue(all(row['equal'] for row in compare_reads(node, node)))
        for field, value in [('body', b'changed'), ('status', 302), ('content_type', 'text/html')]:
            rust = copy.deepcopy(node)
            rust['reportExportPg:votes.csv:get'][field] = value
            failed = [row for row in compare_reads(node, rust) if not row['equal']]
            self.assertEqual(failed, [dict(scenario='reportExportPg:votes.csv:get', equal=False,
                                           different_fields=[field])])

    def test_missing_or_extra_read_cannot_pass(self):
        from reads import compare_reads
        node, rust = self.fixture(), self.fixture()
        del rust['metadataQuery:handoff']
        with self.assertRaises(RuntimeError):
            compare_reads(node, rust)
        with self.assertRaises(RuntimeError):
            compare_reads(node, dict(node, unexpected={}))

    def test_export_subtype_counts_cannot_hide_a_missing_subtype(self):
        import json
        from harness import HERE
        contract = json.loads((HERE/'routes.json').read_text())['reportExportPg']
        log = []
        for subtype in contract['paths']:
            # All successes have the right selector but the wrong subtype.
            log += ['GET /api/v3/reportExport/generated/format.json 127.0.0.1:5100 200'] * subtype['minimum_rust_successes']
            log += ['GET /api/v3/reportExport/generated/format.json 127.0.0.1:5100 : 127.0.0.1:5000 502 : 200'] * subtype['expected_node_handoffs']
        log = '\n'.join(log)
        self.assertTrue(serving_matches(routing_counts(route_lines(log, contract)), contract))
        for subtype in contract['paths']:
            self.assertFalse(serving_matches(routing_counts(route_lines(log, subtype)), subtype))
        self.assertEqual(route_lines('GET /api/v3/reportExport/generated/comment-clusters.csv 127.0.0.1:5000 200', contract), [])


class PageComparisonTests(unittest.TestCase):
    def fixture(self):
        from pages import PAGES
        return {route + ':' + kind: {'status':200, 'content_type':'text/html',
                                    'body':b'' if kind == 'head' else b'<p>Generated</p>'}
                for route in PAGES for kind in ['get', 'head', 'handoff']}

    def test_page_body_status_and_type_changes_fail(self):
        import copy
        from pages import compare_pages
        node = self.fixture()
        self.assertTrue(all(row['equal'] for row in compare_pages(node, node)))
        for field, value in [('body', b'<p>Changed</p>'), ('status', 302),
                             ('content_type', 'application/json')]:
            rust = copy.deepcopy(node)
            rust['conversationPage:get'][field] = value
            failed = [row for row in compare_pages(node, rust) if not row['equal']]
            self.assertEqual(failed, [{'scenario':'conversationPage:get', 'equal':False,
                                      'different_fields':[field]}])

    def test_missing_page_case_cannot_pass(self):
        from pages import compare_pages
        node, rust = self.fixture(), self.fixture()
        del rust['conversationPage:handoff']
        with self.assertRaises(RuntimeError):
            compare_pages(node, rust)

if __name__=='__main__':unittest.main()


class ImportanceDisplayTests(unittest.TestCase):
    def test_named_counts_exception_rejects_count_identity_and_base_mutations(self):
        import copy
        from harness import importance_display_checks
        node={'exit':0,'json':{'ok':True,'error':None,'data':{'comments':[{'tid':n,'txt':str(n),'important':None,'voters':None} for n in [0,1]],'importance':{'state':'unavailable','error':'capability_unavailable','read_at_ms':None}}},'artifacts':{}}
        rust=copy.deepcopy(node)
        for r in rust['json']['data']['comments']:r.update(important=0,voters=0)
        rust['json']['data']['importance']={'schema':'statement-importance/1','conversation_id':'2p027generated','state':'observed','read_at_ms':1,'scope':'current active, unmuted, participant-visible comments; latest vote per participant; not verified people or historical job inputs'}
        self.assertTrue(all(importance_display_checks(node,rust).values()))
        for key, value in [('important',1),('voters',1),('important',False),('tid',9),('txt','changed')]:
            bad=copy.deepcopy(rust);bad['json']['data']['comments'][0][key]=value
            self.assertFalse(all(importance_display_checks(node,bad).values()))
        for key,value in [('read_at_ms',None),('schema','bad'),('conversation_id','other')]:
            bad=copy.deepcopy(rust);bad['json']['data']['importance'][key]=value
            self.assertFalse(all(importance_display_checks(node,bad).values()))

    def test_absent_route_error_is_exact_for_this_fixture(self):
        import copy
        from harness import importance_display_checks
        node={'exit':0,'json':{'ok':True,'error':None,'data':{'comments':[{'tid':n,'txt':str(n),'important':None,'voters':None} for n in [0,1]],'importance':{'state':'unavailable','error':'capability_unavailable','read_at_ms':None}}},'artifacts':{}}
        rust=copy.deepcopy(node)
        for row in rust['json']['data']['comments']:row.update(important=0,voters=0)
        rust['json']['data']['importance']={'schema':'statement-importance/1','conversation_id':'2p027generated','state':'observed','read_at_ms':1,'scope':'current active, unmuted, participant-visible comments; latest vote per participant; not verified people or historical job inputs'}
        self.assertTrue(all(importance_display_checks(node,rust).values()))
        for code in ['operation_failed','transport_unavailable','forbidden',None]:
            bad=copy.deepcopy(node);bad['json']['data']['importance']['error']=code
            self.assertFalse(all(importance_display_checks(bad,rust).values()))


class ReportCommentsTests(unittest.TestCase):
    def fixture(self):
        from report_comments import cases
        projected = dict(status=200, content_type='application/json', body=b'[{"tid":1}]')
        node, rust = {}, {}
        for actor, level in cases():
            name = f'reportComments:{actor}:mod_gt={level}'
            node[name] = dict(projected=projected.copy(), typed=dict(status=404, body=b'missing'))
            rust[name] = dict(projected=projected.copy(), typed=projected.copy())
        return node, rust

    def test_projection_preserves_order_text_and_missing_fields(self):
        from report_comments import project
        self.assertEqual(project('[{"ignored":1,"txt":"é\\n\\\"","tid":2,"agree_count":0},{"pid":4,"tid":1}]'),
                         '[{"txt":"é\\n\\\"","tid":2,"agree_count":0},{"pid":4,"tid":1}]'.encode())

    def test_projection_and_off_response_mutations_fail(self):
        import copy
        from report_comments import compare_report_comments
        node, rust = self.fixture()
        self.assertTrue(all(row['equal'] for row in compare_report_comments(node, rust)))
        for field, value in [('body', b'[]'), ('status', 404), ('content_type', 'text/html')]:
            bad = copy.deepcopy(rust)
            bad['reportComments:owner:mod_gt=0']['typed'][field] = value
            self.assertEqual(sum(not row['equal'] for row in compare_report_comments(node, bad)), 1)
        bad = copy.deepcopy(node)
        bad['reportComments:anonymous:mod_gt=-2']['typed']['status'] = 200
        self.assertEqual(sum(not row['equal'] for row in compare_report_comments(bad, rust)), 1)
        del rust['reportComments:owner:mod_gt=0']
        with self.assertRaises(RuntimeError):
            compare_report_comments(node, rust)

    def test_report_selector_requires_every_get_and_head_without_handoff(self):
        from harness import load_routes
        contract = load_routes()['reportComments']
        self.assertEqual(contract['expected_requests'], 12)
        self.assertTrue(serving_matches(dict(requests=12, rust_200=12, rust_fallbacks=0), contract))
        for counts in [dict(requests=12, rust_200=11, rust_fallbacks=1),
                       dict(requests=11, rust_200=11, rust_fallbacks=0)]:
            self.assertFalse(serving_matches(counts, contract))
