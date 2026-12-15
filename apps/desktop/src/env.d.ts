// Module types for the imports Vite handles: style sheets and `?url` assets.
declare module "*.css";
declare module "*?url" {
  const url: string;
  export default url;
}
