#!/usr/bin/env node
import { App } from 'aws-cdk-lib';
import { QuietBoxStack } from '../quietBox';

// Standalone entry point: operators synthesize and deploy only this test infrastructure.
new QuietBoxStack(new App(), 'PolisQuietBox', { env: { region: 'us-east-1' } });
