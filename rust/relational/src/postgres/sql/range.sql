SELECT pg_catalog.format_type(rngsubtype,NULL),pg_catalog.format_type(rngtypid,NULL),pg_catalog.format_type(rngmultitypid,NULL),
 CASE WHEN rngcollation<>0 THEN rngcollation::regcollation::text END,
 CASE WHEN rngcanonical<>0 THEN rngcanonical::regprocedure::text END,
 CASE WHEN rngsubdiff<>0 THEN rngsubdiff::regprocedure::text END FROM pg_catalog.pg_range WHERE rngtypid=$1 OR rngmultitypid=$1
