"use client";

import { createContext, useContext, useState, type ReactNode } from "react";
import { useI18n } from "@/lib/i18n/context";
// Season definitions and localizations from json.tarkov.dev/pvp-season/season{,_ru,_en}.
import catalog from "@/lib/seasonal/perks.json";
import "./profile-panels.css";

const ProfileContext = createContext(false);
export const useProfilePanels = () => useContext(ProfileContext);

export function ProfilePanels({ children, perkIds }: {
  children: ReactNode;
  perkIds?: readonly string[];
}) {
  return (
    <ProfileContext.Provider value>
      <div className="profile-panels">
        {!!perkIds?.length && <Perks ids={perkIds} />}
        {children}
      </div>
    </ProfileContext.Provider>
  );
}

type Perk = { id: string; name: string; description: string; points: number | null };

// Season rules have no point cost. Underdog grants free points without a penalty.
const seasonBenefits = new Set([
  "69c41a86383fc5c9ad03f3d5", // Crafting
  "69c41adf883efd5e3b09ccae", // XP
  "69ce5eb3e4b79de94a0d78c8", // Hideout
  "6a578b8c5372fb646802e5fa", // Underdog
]);
function beneficial(perk: Perk) {
  return (perk.points ?? 0) < 0 || seasonBenefits.has(perk.id);
}
function Perks({ ids }: { ids: readonly string[] }) {
  const ru = useI18n().lang === "ru";
  const [open, setOpen] = useState(false);
  const list: Perk[] = [];
  for (const id of ids) {
    // Don't show misleading totals for a newer season with unknown costs.
    if (!Object.hasOwn(catalog, id)) return null;
    const entry = catalog[id as keyof typeof catalog];
    list.push({ id, points: entry.points, ...(ru ? entry.ru : entry.en) });
  }
  const personal = list.filter(x => x.points !== null);
  if (!personal.length) return null;
  const season = list.filter(x => x.points === null);
  const columns = (items: Perk[]) => [
    { title: ru ? "Бонусы" : "Benefits", items: items.filter(beneficial) },
    { title: ru ? "Ограничения" : "Restrictions", items: items.filter(x => !beneficial(x)) },
  ];
  const icon = (x: Perk) => <i aria-hidden="true" style={{backgroundImage:`url(https://assets.tarkov.dev/${x.id}.webp)`}} />;
  function descriptions(items: Perk[]) {
    return <div className="perk-columns">
      {columns(items).map(group => <section key={group.title}>
        <h3>{group.title}</h3>
        {group.items.map(x => <article key={x.id}>
          {icon(x)}
          <div><h4>{x.name}{x.points !== null && <small>{x.points > 0 ? "+" : "−"}{Math.abs(x.points)}</small>}</h4>
            <p>{x.description.trim()}</p>
          </div>
        </article>)}
      </section>)}
    </div>;
  }
  return <section id="perks" className="panel-perks perk-group">
    <button className="perk-trigger" type="button" aria-expanded={open} aria-controls="personal-perks" onClick={()=>setOpen(!open)}>
      {columns(personal).map(({title,items},index) => {
        const total = items.reduce((sum,x) => {
          const points = x.points ?? 0;
          return sum + (index === 0 ? Math.max(0,-points) : Math.max(0,points));
        },0);
        return <span className="perk-side" key={title}>
          <span className="perk-total"><strong>{total}</strong>{title}</span>
          <span className="perk-icons">{items.map(x =>
            <span key={x.id} title={x.name}>{icon(x)}</span>
          )}</span>
        </span>;
      })}
      <span className="perk-chevron" aria-hidden="true" />
      <span className="sr-only">{ru?"Личные модификаторы":"Personal modifiers"}</span>
    </button>
    <div id="personal-perks" className="perk-drawer" inert={!open}>
      <div>
        {descriptions(personal)}
        {!!season.length && <details className="season-rules">
          <summary>{ru?"Общие условия сезона":"Season rules"}</summary>
          {descriptions(season)}
        </details>}
      </div>
    </div>
  </section>;
}
