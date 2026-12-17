# TMDB

Configure a TMDB API key or v4 read access token. Identity resolution uses the same credentials and API base as scraping.

| Kind      | Supported conversions                 |
| --------- | ------------------------------------- |
| Movie     | TMDB ↔ IMDb                           |
| TV series | TMDB ↔ IMDb, TMDB ↔ TVDB, IMDb ↔ TVDB |

`/find` must return one result in the requested category. Movies, series, seasons and episodes are not interchangeable. For a non-TMDB target the extension reads the matched movie or series `/external_ids` and checks the returned TMDB ID. Only requested destinations are returned.

Scraping preserves IDs confirmed by Find even when the detail response omits them. Conflicting IDs, ambiguous matches and request failures are errors. An unmatched supported ID does not fall back to title search.
