FROM node:22-alpine
WORKDIR /app
COPY package.json ./
RUN npm install --omit=dev --no-audit --no-fund
COPY index.mjs ./
RUN mkdir -p /vault-state && chown -R node:node /app /vault-state
USER node
CMD ["node", "index.mjs"]
