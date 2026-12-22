export default function HeaderIcon({ name }: { name: string }) {
  return (
    <svg className="header-icon" viewBox="0 0 24 24" aria-hidden="true">
      <use href={`/header-icons.svg#${name}`} />
    </svg>
  );
}
