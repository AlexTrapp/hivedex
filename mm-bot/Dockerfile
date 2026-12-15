FROM node:22-alpine
WORKDIR /app
COPY package.json ./
RUN npm install --omit=dev --no-audit --no-fund
COPY index.mjs ./
RUN mkdir -p /mm-state && chown -R node:node /app /mm-state
USER node
EXPOSE 8090
CMD ["node", "index.mjs"]
