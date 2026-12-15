import type { ComponentProps } from "react";

// All images in this client were already unoptimized, so keep the same URLs.
export default function PlainImage(props: ComponentProps<"img"> & { unoptimized: true }) {
  if (!props.unoptimized) throw new Error("this client only supports original image URLs");
  const image: ComponentProps<"img"> & { unoptimized?: true } = { ...props };
  delete image.unoptimized;
  // eslint-disable-next-line @next/next/no-img-element -- no Next image server in this client
  return <img {...image} alt={image.alt ?? ""} />;
}
