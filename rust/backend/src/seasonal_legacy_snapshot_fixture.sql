INSERT INTO season_cycles VALUES ('seasonal','fixture',1,100,1,'profile_section');
INSERT INTO season_cycles VALUES ('seasonal','nullable',1,NULL,0,NULL);
INSERT INTO player_profiles(mode,cycle_id,aid,nickname,profile_updated_at,last_access_at,experience,pmc_raids,scav_raids,pmc_survived,pmc_deaths,pmc_kills,killed_pmc,first_seen_at,last_seen_at,linked_pvp_achievements,linked_pvp_profile_updated_at) VALUES
 ('seasonal','fixture',42,'ok',2,2,1,1,0,1,0,1,0,1,2,'[1,2]',2),
 ('seasonal','fixture',43,'badJSON',2,2,1,1,0,1,0,1,0,1,2,'invalid',2),
 ('regular','fixture',42,'other',2,2,1,1,0,1,0,1,0,1,2,'[3]',NULL);
INSERT INTO progression_snapshots(id,mode,cycle_id,aid,profile_updated_at,upstream_updated_at,captured_at,local_date,prestige,total_raids,survived) VALUES
 (3,'seasonal','fixture',42,1,1,1,'2026-12-17',0,8,3),
 (9,'seasonal','fixture',42,2,2,2,'2026-12-18',0,19,6),
 (10,'regular','fixture',42,2,2,2,'2026-12-18',0,99,97);
INSERT INTO progression_intervals(mode,cycle_id,aid,from_snapshot_id,to_snapshot_id,ended_at,local_date,elapsed_days,status,experience,pmc_raids,scav_raids,pmc_survived,pmc_deaths,pmc_kills,killed_pmc)
 VALUES ('seasonal','fixture',42,3,9,2,'2026-12-18',1,'valid',1,1,0,1,0,1,0);
UPDATE sqlite_sequence SET seq=300 WHERE name='progression_snapshots';
UPDATE risk_population_revisions SET revision=89 WHERE scope='seasonal';
