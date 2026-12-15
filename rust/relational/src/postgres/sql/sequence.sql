SELECT pg_catalog.format_type(seqtypid,NULL),seqstart::text,seqincrement::text,seqmin::text,seqmax::text,seqcache::text,seqcycle FROM pg_catalog.pg_sequence WHERE seqrelid=$1
