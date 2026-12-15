SELECT CASE aggkind WHEN 'n' THEN 'normal' WHEN 'o' THEN 'ordered_set' ELSE 'hypothetical_set' END,
 aggtransfn::regprocedure::text,pg_catalog.format_type(aggtranstype,NULL),
 CASE WHEN aggfinalfn<>0 THEN aggfinalfn::regprocedure::text END,
 CASE WHEN aggcombinefn<>0 THEN aggcombinefn::regprocedure::text END,agginitval
 FROM pg_catalog.pg_aggregate WHERE aggfnoid=$1
