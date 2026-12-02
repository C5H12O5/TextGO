import { paraglideMiddleware } from '$lib/paraglide/server';
import type { Handle } from '@sveltejs/kit/hooks';

// creating a handle to use the paraglide middleware
const paraglideHandle: Handle = ({ event, resolve }) => {
  // Paraglide redirects page loads (Sec-Fetch-Dest: document) to a localized URL. Only the dev
  // server does this: the production build has no server, and the client picks the locale itself.
  // WebKit sometimes stalls on that redirect while the hidden windows load at once, leaving a
  // window blank, so serve every window's page as it was requested, as in production.
  const headers = new Headers(event.request.headers);
  headers.delete('sec-fetch-dest');
  const request = new Request(event.request, { headers });

  return paraglideMiddleware(request, ({ request: localizedRequest, locale }) => {
    return resolve(
      { ...event, request: localizedRequest },
      {
        transformPageChunk: ({ html }) => {
          return html.replace('%lang%', locale);
        }
      }
    );
  });
};

export const handle: Handle = paraglideHandle;
