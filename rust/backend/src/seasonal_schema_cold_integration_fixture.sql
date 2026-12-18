INSERT INTO player_profiles(mode,cycle_id,aid,nickname,profile_updated_at,last_access_at,experience,pmc_raids,scav_raids,pmc_survived,pmc_deaths,pmc_kills,killed_pmc,first_seen_at,last_seen_at)
VALUES ('regular','fixture',1,'regular',10,10,1,1,0,1,0,1,0,10,10), ('seasonal','fixture',2,'seasonal',10,10,1,1,0,1,0,1,0,10,10);
UPDATE player_profiles SET last_access_at=11 WHERE mode='seasonal';
INSERT INTO progression_snapshots(mode,cycle_id,aid,profile_updated_at,upstream_updated_at,captured_at,local_date)
VALUES ('seasonal','fixture',2,10,10,10,'2026-12-18');
