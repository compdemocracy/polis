-- PostgreSQL 17, after 000060. Run in a read-only transaction with
-- search_path = pg_catalog. Bind $1 (oid) to the intended installer login.
-- The observer needs only catalog access. One row, no login names or app data.
-- A clear catalog cannot predict locks, data checks or changes during DDL.
WITH RECURSIVE installer(id) AS (SELECT oid FROM pg_roles WHERE oid = $1::oid AND rolcanlogin),
  -- Shared with report/routing-privileges.sql. Traverse actual grants, since
  -- pg_has_role alone treats every superuser as a member of every role.
  roles AS (
    SELECT to_regrole('polis_routing_reader')::oid AS reader,
           to_regrole('polis_math_worker')::oid AS math,
           to_regrole('polis_queue_executor')::oid AS executor,
           to_regrole('polis_queue_owner')::oid AS owner_id,
           to_regrole('rds_superuser')::oid AS platform,
           (SELECT oid FROM pg_namespace WHERE nspname = 'public') AS ns
  ),
  relations AS (
    SELECT c.oid, c.relname, c.relkind, c.relowner, c.reloptions
    FROM pg_class c JOIN roles ON c.relnamespace = roles.ns
  ),
  objects AS (
    SELECT (SELECT oid FROM relations WHERE relname = 'math_routing_weights') AS weights,
           (SELECT oid FROM pg_proc, roles WHERE pronamespace = roles.ns
              AND proname = 'pq_claim'
              AND proargtypes = ARRAY['text'::regtype::oid,'int2'::regtype,'uuid'::regtype,
                                        'uuid'::regtype,'int4'::regtype,'text'::regtype,
                                        'text[]'::regtype]::oidvector) AS claim
  ),
  -- SET follows only SET edges from the session identity. Each identity
  -- then gets its own inherited privileges. ADMIN changes neither path.
  identities(login, acting) AS (
    SELECT oid, oid FROM pg_roles, roles
    WHERE rolcanlogin OR oid IN (reader, math, executor)
    UNION
    SELECT i.login, m.roleid FROM identities i
    JOIN pg_auth_members m ON m.member = i.acting AND m.set_option
  ),
  inherited(login, acting, member_of) AS (
    SELECT login, acting, acting FROM identities
    UNION
    SELECT i.login, i.acting, m.roleid FROM inherited i
    JOIN pg_auth_members m ON m.member = i.member_of AND m.inherit_option
  ),
  rights AS (
    SELECT login, acting, bool_or(member_of = reader) AS reads,
           bool_or(member_of = math) AS computes,
           bool_or(member_of = executor) AS executes
    FROM inherited CROSS JOIN roles GROUP BY login, acting
  ),
  principals AS (
    SELECT login, bool_or(reads) AS reader_login, bool_or(computes) AS math_login,
           bool_or(executes) AS executor_login
    FROM rights GROUP BY login
  ),
  restricted AS (
    SELECT * FROM rights JOIN principals USING (login)
    WHERE reader_login OR math_login
  ),
  violations(reason, principal, identity_id) AS (
    SELECT 'missing routing role or schema', NULL::oid, NULL::oid FROM roles
    WHERE reader IS NULL OR math IS NULL OR executor IS NULL OR owner_id IS NULL OR ns IS NULL
    UNION ALL
    SELECT 'missing required relation: ' || name, NULL, NULL
    FROM unnest(ARRAY['math_main','votes','math_routing_weights','polis_queue_jobs',
                      'polis_queue_runs','polis_queue_heads','polis_queue_attempts',
                      'polis_queue_requests']) name
    WHERE NOT EXISTS (SELECT FROM relations WHERE relname = name)
    UNION ALL
    SELECT 'public access to weights', NULL, NULL FROM objects
    WHERE has_table_privilege(0::oid, weights, 'SELECT,INSERT,UPDATE,DELETE,TRUNCATE,REFERENCES,TRIGGER,MAINTAIN')
       OR has_any_column_privilege(0::oid, weights, 'SELECT,INSERT,UPDATE,REFERENCES')
    UNION ALL
    SELECT 'executor or claim privileges', executor, executor FROM roles, objects
    WHERE has_function_privilege(executor, claim, 'EXECUTE') IS NOT TRUE
       OR has_function_privilege(executor, claim, 'EXECUTE WITH GRANT OPTION')
       OR NOT has_schema_privilege(executor, ns, 'USAGE')
       OR has_function_privilege(0::oid, claim, 'EXECUTE')
       OR has_any_column_privilege(executor, weights, 'SELECT')
       OR EXISTS (SELECT FROM principals WHERE login = executor AND (reader_login OR math_login))
    UNION ALL
    SELECT 'conflicting routing memberships', login, login FROM principals
    WHERE (reader_login AND (math_login OR executor_login))
       OR (math_login AND NOT EXISTS (
         SELECT FROM rights r WHERE r.login = principals.login AND r.acting = r.login AND r.computes))
    UNION ALL
    SELECT 'owner, administrator or broad access', login, acting
    FROM restricted JOIN pg_roles r ON r.oid = acting CROSS JOIN roles CROSS JOIN installer
    WHERE r.rolsuper OR r.rolcreaterole
       OR pg_has_role(acting, owner_id, 'USAGE') OR pg_has_role(acting, installer.id, 'USAGE')
       OR pg_has_role(acting, platform, 'USAGE')
       OR pg_has_role(acting, 'pg_read_all_data', 'USAGE')
       OR pg_has_role(acting, 'pg_write_all_data', 'USAGE')
       OR pg_has_role(acting, 'pg_maintain', 'USAGE')
    UNION ALL
    SELECT 'schema or claim privileges', login, acting FROM restricted, roles, objects
    WHERE ((acting = login OR reads OR computes) AND NOT has_schema_privilege(acting, ns, 'USAGE'))
       OR has_schema_privilege(acting, ns, 'CREATE')
       OR has_function_privilege(acting, claim, 'EXECUTE') IS DISTINCT FROM executes
       OR has_function_privilege(acting, claim, 'EXECUTE WITH GRANT OPTION')
    UNION ALL
    SELECT 'weights privileges', login, acting FROM restricted, objects
    WHERE (reader_login AND (acting = login OR reads) AND NOT has_table_privilege(acting, weights, 'SELECT'))
       OR (math_login AND has_any_column_privilege(acting, weights, 'SELECT'))
       OR has_any_column_privilege(acting, weights, 'INSERT,UPDATE,REFERENCES')
       OR has_table_privilege(acting, weights, 'DELETE,TRUNCATE,TRIGGER,MAINTAIN')
    UNION ALL
    -- Match the loader's application relation boundary, including column grants.
    SELECT 'reader access outside weights', login, acting FROM restricted
    WHERE reader_login AND EXISTS (
      SELECT FROM relations c WHERE relkind IN ('r','v','m','p','f')
        AND relname NOT IN ('math_routing_weights','migrations')
        AND NOT EXISTS (SELECT FROM pg_depend d WHERE d.classid = 'pg_class'::regclass
                         AND d.objid = c.oid AND d.deptype = 'e')
        AND (has_any_column_privilege(acting, c.oid, 'SELECT,INSERT,UPDATE,REFERENCES')
             OR has_table_privilege(acting, c.oid, 'DELETE,TRUNCATE,TRIGGER,MAINTAIN'))
    )
    UNION ALL
    SELECT 'math input privileges', login, acting FROM restricted
    WHERE math_login AND EXISTS (
      SELECT FROM relations c WHERE relname IN ('math_main','votes')
      AND (((computes OR acting = login) AND NOT has_table_privilege(acting, c.oid, 'SELECT'))
           OR has_any_column_privilege(acting, c.oid, 'INSERT,UPDATE,REFERENCES,SELECT WITH GRANT OPTION')
           OR has_table_privilege(acting, c.oid, 'DELETE,TRUNCATE,TRIGGER,MAINTAIN'))
    )
    UNION ALL
    SELECT 'math queue privileges', login, acting FROM restricted
    WHERE math_login AND EXISTS (
      SELECT FROM relations c
      WHERE relname IN ('polis_queue_jobs','polis_queue_runs','polis_queue_heads',
                        'polis_queue_attempts','polis_queue_requests')
        AND (has_table_privilege(acting, c.oid, 'SELECT,DELETE,TRUNCATE,TRIGGER,MAINTAIN')
          OR has_any_column_privilege(acting, c.oid, 'INSERT,UPDATE,REFERENCES,SELECT WITH GRANT OPTION')
          OR ARRAY(SELECT attname::text FROM pg_attribute
                   WHERE attrelid = c.oid AND attnum > 0 AND NOT attisdropped
                     AND has_column_privilege(acting, c.oid, attnum, 'SELECT')
                   ORDER BY attname)
             <> CASE WHEN computes AND relname = 'polis_queue_jobs'
                     THEN ARRAY['env','job_id','stage','state','updated_at']
                     ELSE ARRAY[]::text[] END)
    )
  )
  -- End shared checks.
  , required(name, kind) AS (
    VALUES ('math_job_chains','r'), ('math_job_admissions','r'), ('math_job_results','r'),
           ('math_job_inputs','r'), ('delphi_jobs','r'), ('math_routing_weights','v'),
           ('polis_queue_jobs','r'), ('polis_queue_runs','r'), ('polis_queue_heads','r'),
           ('polis_queue_requests','r'), ('polis_queue_attempts','r')
  ),
  new_functions(signature) AS (
    SELECT unnest(ARRAY[
    'public.routing_write_fence()',
    'public.routing_admit(text,integer,text,text,bigint,bigint,text,uuid,text,uuid,text,text,bigint,bigint,bigint,text,text,text,bigint,text,text,uuid,uuid,text,smallint,integer,text,text,jsonb)',
    'public.routing_claim(text,smallint,uuid,uuid,integer,integer[],text[],bigint,text)',
    'public.routing_settle(text,integer,text,bigint,bigint,text,text,uuid,uuid,text,text,text,bigint,bigint,uuid,text,boolean,uuid,uuid,bigint,text,text,text,text,text,boolean)',
    'public.routing_publish(text,integer,text,uuid,uuid,uuid,bigint,bigint,bigint,text,text,text,bytea,text,jsonb,text)'
    ])
  ),
  -- Global defaults replace the built-in ACL. Per-schema defaults add to it.
  -- Other grantees are stripped before the final ACL comparison.
  creators(creator, kind) AS (
    SELECT id, 'r'::"char" FROM installer
    UNION SELECT owner_id, 'r' FROM roles
    UNION SELECT owner_id, 'f' FROM roles
  ),
  owner_defaults AS (
    SELECT creator, kind, a.privilege_type, a.is_grantable
    FROM creators CROSS JOIN roles
    LEFT JOIN pg_default_acl d ON d.defaclrole = creator AND d.defaclobjtype = kind
                              AND d.defaclnamespace = 0
    CROSS JOIN LATERAL aclexplode(coalesce(d.defaclacl, acldefault(kind, creator))) a
    WHERE a.grantee = creator
    UNION
    SELECT creator, kind, a.privilege_type, a.is_grantable
    FROM creators CROSS JOIN roles
    JOIN pg_default_acl d ON d.defaclnamespace = ns
    CROSS JOIN LATERAL aclexplode(d.defaclacl) a
    WHERE d.defaclrole = creator AND d.defaclobjtype = kind AND a.grantee = creator
  ),
  problems(reason) AS (
    SELECT reason FROM violations
    UNION ALL SELECT 'installer login missing' WHERE NOT EXISTS (SELECT FROM installer)
    UNION ALL SELECT 'installer needs schema USAGE, CREATE and SET ROLE'
    FROM installer, roles WHERE NOT has_schema_privilege(id, ns, 'USAGE')
       OR NOT has_schema_privilege(id, ns, 'CREATE') OR NOT pg_has_role(id, owner_id, 'SET')
    UNION ALL SELECT 'installer needs migration history access'
    FROM installer WHERE NOT EXISTS (
      SELECT FROM relations WHERE relname = 'migrations' AND has_table_privilege(id, oid, 'SELECT')
        AND has_table_privilege(id, oid, 'INSERT'))
    UNION ALL SELECT 'installer needs source columns'
    FROM installer WHERE EXISTS (
      SELECT FROM unnest(ARRAY['zid','math_env','math_tick','modified','last_vote_timestamp']) col
      WHERE NOT EXISTS (
        SELECT FROM relations c JOIN pg_attribute a ON a.attrelid = c.oid
        WHERE relname = 'math_main' AND attname = col AND NOT attisdropped
          AND has_column_privilege(id, c.oid, attnum, 'SELECT')))
    UNION ALL SELECT 'queue owner needs schema USAGE, CREATE and database TEMP'
    FROM roles WHERE NOT has_schema_privilege(owner_id, ns, 'USAGE')
       OR NOT has_schema_privilege(owner_id, ns, 'CREATE')
       OR NOT has_database_privilege(owner_id, current_database(), 'TEMP')
    UNION ALL SELECT 'missing procedural language access'
    FROM installer, roles WHERE NOT EXISTS (
      SELECT FROM pg_language WHERE lanname = 'plpgsql'
        AND has_language_privilege(id, oid, 'USAGE') AND has_language_privilege(owner_id, oid, 'USAGE'))
    UNION ALL SELECT 'queue object missing or changed: ' || name
    FROM required CROSS JOIN roles LEFT JOIN relations c ON c.relname = name
    WHERE c.oid IS NULL OR c.relkind::text <> kind OR c.relowner <> owner_id
       OR (name = 'math_routing_weights' AND reloptions IS DISTINCT FROM ARRAY['security_barrier=true'])
       OR NOT has_table_privilege(owner_id, c.oid, 'SELECT')
       OR (name = 'math_job_results' AND NOT has_table_privilege(owner_id, c.oid, 'REFERENCES'))
       OR (name IN ('math_job_chains','math_job_admissions','math_job_results')
           AND NOT has_table_privilege(owner_id, c.oid, 'TRIGGER'))
    UNION ALL SELECT 'weights columns changed' FROM objects
    WHERE ARRAY(SELECT attname::text || ' ' || format_type(atttypid, atttypmod)
                FROM pg_attribute WHERE attrelid = weights AND attnum > 0 AND NOT attisdropped
                ORDER BY attnum)
          <> ARRAY['env text','zid integer','chain_key text','root_job_id uuid','job_id uuid',
                   'order_key bigint','code_digest text','output bytea','output_sha256 text',
                   'facts jsonb','created_at timestamp with time zone','chain_state text','chain_state_reason text']
    UNION ALL SELECT 'claim function missing or incompatible' FROM objects, roles
    WHERE NOT EXISTS (SELECT FROM pg_proc WHERE oid = claim AND proowner = owner_id
      AND prokind = 'f' AND prorettype = 'jsonb'::regtype AND NOT proretset
      AND proargnames = ARRAY['p_env','p_priority','p_owner','p_attempt','p_lease_seconds','p_worker_class','p_kinds'])
    UNION ALL SELECT 'new object name in use'
    WHERE EXISTS (SELECT FROM relations WHERE relname IN
                    ('math_routing_heads','math_routing_source','math_routing_heads_pkey'))
       OR EXISTS (SELECT FROM pg_type, roles WHERE typnamespace = ns
                  AND typname IN ('math_routing_heads','math_routing_source'))
       OR EXISTS (SELECT FROM pg_trigger JOIN relations c ON tgrelid = c.oid
                  WHERE relname IN ('math_job_chains','math_job_admissions','math_job_results')
                    AND tgname = relname || '_routing_write_fence')
       OR EXISTS (
         -- Look up signatures without requiring observer USAGE on public.
         SELECT FROM new_functions, pg_proc, roles
         WHERE pronamespace = ns AND 'public.' || proname = split_part(signature, '(', 1)
           AND ARRAY(SELECT unnest(proargtypes)) = ARRAY(
             SELECT arg::regtype::oid
             FROM unnest(string_to_array(rtrim(split_part(signature, '(', 2), ')'), ',')) arg
           ))
    UNION ALL SELECT 'changed owner default privileges' WHERE EXISTS (
      SELECT creator, kind, privilege_type, is_grantable
      FROM creators CROSS JOIN LATERAL aclexplode(acldefault(kind, creator))
      WHERE grantee = creator EXCEPT SELECT * FROM owner_defaults)
      OR EXISTS (SELECT FROM owner_defaults WHERE is_grantable)
  ),
  outside_roles AS (
    SELECT r.oid, weights FROM pg_roles r CROSS JOIN objects CROSS JOIN roles
    WHERE NOT r.rolsuper AND r.oid <> owner_id AND r.oid <> executor
      AND NOT EXISTS (SELECT FROM restricted WHERE login = r.oid)
  )
SELECT CASE WHEN EXISTS (SELECT FROM problems) THEN 'BLOCKED'
            WHEN EXISTS (SELECT FROM pg_event_trigger WHERE evtenabled IN ('O','A'))
              THEN 'REVIEW DDL TRIGGERS'
            ELSE 'CLEAR FOR CHECKS SHOWN' END AS catalog_status,
       ARRAY(SELECT DISTINCT reason FROM problems ORDER BY reason) AS blockers,
       (SELECT count(*) FROM outside_roles WHERE has_any_column_privilege(oid, weights, 'SELECT'))
         AS other_readers,
       (SELECT count(*) FROM outside_roles
        WHERE has_any_column_privilege(oid, weights, 'INSERT,UPDATE,REFERENCES')
           OR has_table_privilege(oid, weights, 'DELETE,TRUNCATE,TRIGGER,MAINTAIN'))
         AS other_writers_or_maintainers,
       (SELECT count(*) FROM pg_event_trigger WHERE evtenabled IN ('O','A')) AS enabled_ddl_triggers,
       'Undetermined until history, locks, drain, bindings, tails, scope count, winners and final grants are checked' AS installation;
