import { connection } from "next/server";
import LeaderboardPage from "./next-client";

export default async function LeaderboardRoute() {
  await connection();
  return <LeaderboardPage />;
}
