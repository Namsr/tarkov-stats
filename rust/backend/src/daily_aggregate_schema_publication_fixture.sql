INSERT INTO daily_aggregates VALUES ('arena','fixture','2026-12-18','score','raids',1,5,2.5,1,3,2,0.8,77,1);
CREATE TEMP TABLE progression_aggregate_stage AS SELECT * FROM daily_aggregates WHERE 0;
INSERT INTO progression_aggregate_stage VALUES ('regular','fixture','2026-12-18','score','raids',1,5,7.5,1,3,2,0.8,77,1);
