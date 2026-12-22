import * as cdk from 'aws-cdk-lib';
import { Template } from 'aws-cdk-lib/assertions';
import { CdkStack } from '../lib/cdk-stack';
import {
  NARRATIVE_BOX_HARD_CAP_MINUTES, NARRATIVE_BOX_INSTANCE_TYPE, NARRATIVE_BOX_NAME,
  NARRATIVE_SEALING_ALGORITHM,
} from '../narrativeBox';

// The production stack as deployed (-c enableCiEc2=true), with or without
// -c enableNarrativeBox=true. Bundling is skipped as in buildBox.test.ts.
// The digest is made up; no image is pulled by a synth.
const DIGEST = 'sha256:' + 'ab'.repeat(32);
const synth = (context: Record<string, unknown> = {}) => {
  const app = new cdk.App({
    context: { 'aws:cdk:bundling-stacks': [], enableCiEc2: true, ...context },
  });
  const stack = new CdkStack(app, 'CdkStack', {
    env: { account: '123456789012', region: 'us-east-1' },
    envFile: '/dev/null',
    enableSSHAccess: false,
    enableOllama: false,
  });
  return Template.fromStack(stack).toJSON() as { Resources: Record<string, any>; Outputs?: Record<string, any> };
};

const byType = (resources: Record<string, any>, type: string, prefix: string) =>
  Object.entries(resources).filter(([id, r]) => r.Type === type && id.startsWith(prefix));
const only = (resources: Record<string, any>, type: string, prefix: string) => {
  const found = byType(resources, type, prefix);
  expect(found).toHaveLength(1);
  return { id: found[0][0], props: found[0][1].Properties };
};
const asList = (x: unknown) => ([] as any[]).concat(x);
const statements = (doc: any) =>
  (doc.Statement as any[]).map((s) => ({ ...s, Action: asList(s.Action) as string[] }));
const userData = (template: any): string => {
  const ud = template.LaunchTemplateData.UserData['Fn::Base64'];
  return typeof ud === 'string' ? ud : JSON.stringify(ud);
};

describe('enableNarrativeBox off', () => {
  const off = synth();
  test('adds nothing', () => {
    expect(Object.keys(off.Resources).filter((id) => id.startsWith('NarrativeBox'))).toEqual([]);
    expect(Object.keys(off.Outputs ?? {}).filter((id) => id.startsWith('NarrativeBox'))).toEqual([]);
  });
  test('creates no KMS key and gives the Delphi role nothing new', () => {
    expect(byType(off.Resources, 'AWS::KMS::Key', '')).toEqual([]);
    const json = JSON.stringify(off.Resources);
    expect(json).not.toContain('autoscaling:SetDesiredCapacity');
    expect(json).not.toContain(NARRATIVE_BOX_NAME);
  });
  test('is the same template as an explicit false', () => {
    expect(synth({ enableNarrativeBox: 'false' })).toEqual(off);
  });

  test('turning it on only adds: every existing resource is unchanged', () => {
    const on = synth({ enableNarrativeBox: true, narrativeBoxImageDigest: DIGEST }).Resources;
    for (const [id, resource] of Object.entries(off.Resources)) expect([id, on[id]]).toEqual([id, resource]);
    const added = Object.keys(on).filter((id) => !(id in off.Resources));
    expect(added.every((id) => id.startsWith('NarrativeBox'))).toBe(true);
  });
});

describe('enableNarrativeBox on', () => {
  const on = synth({ enableNarrativeBox: true, narrativeBoxImageDigest: DIGEST });
  const r = on.Resources;
  const role = only(r, 'AWS::IAM::Role', 'NarrativeBoxBoxRole');
  const rolePolicy = statements(only(r, 'AWS::IAM::Policy', 'NarrativeBoxBoxRoleDefaultPolicy').props.PolicyDocument);
  const key = only(r, 'AWS::KMS::Key', 'NarrativeBoxSealingKey');
  const keyPolicy = statements(key.props.KeyPolicy);
  const template = only(r, 'AWS::EC2::LaunchTemplate', 'NarrativeBoxLaunchTemplate').props;
  const roleRef = { 'Fn::GetAtt': [role.id, 'Arn'] };
  const keyRef = { 'Fn::GetAtt': [key.id, 'Arn'] };

  test('the key is asymmetric RSA_4096 for encryption, and retained', () => {
    expect(key.props.KeySpec).toBe('RSA_4096');
    expect(key.props.KeyUsage).toBe('ENCRYPT_DECRYPT');
    expect(r[key.id].DeletionPolicy).toBe('Retain');
    expect(only(r, 'AWS::KMS::Alias', 'NarrativeBoxSealingKey').props.AliasName).toBe('alias/polis-narrative-sealing');
  });

  test('the key policy allows Decrypt to the narrative role only, with OAEP SHA-256 only', () => {
    const allowsDecrypt = keyPolicy.filter((s) => s.Effect === 'Allow' &&
      s.Action.some((a: string) => a === 'kms:Decrypt' || a === 'kms:*' || a === 'kms:Decrypt*'));
    expect(allowsDecrypt).toHaveLength(1);
    expect(allowsDecrypt[0].Principal).toEqual({ AWS: roleRef });
    expect(allowsDecrypt[0].Action).toEqual(['kms:Decrypt']);
    expect(allowsDecrypt[0].Condition).toEqual({ StringEquals: { 'kms:EncryptionAlgorithm': NARRATIVE_SEALING_ALGORITHM } });
  });

  test('the key policy denies Decrypt to every other principal, and ReEncrypt and grants to all', () => {
    const deny = keyPolicy.filter((s) => s.Effect === 'Deny');
    const decryptDeny = deny.find((s) => s.Action.includes('kms:Decrypt'))!;
    expect(decryptDeny.Principal).toEqual({ AWS: '*' });
    expect(decryptDeny.Condition).toEqual({ ArnNotEquals: { 'aws:PrincipalArn': roleRef } });
    const rest = deny.find((s) => s.Action.includes('kms:CreateGrant'))!;
    expect(rest.Principal).toEqual({ AWS: '*' });
    expect(rest.Condition).toBeUndefined();
    expect(rest.Action.sort()).toEqual(['kms:CreateGrant', 'kms:ReEncryptFrom', 'kms:ReEncryptTo']);
  });

  test('no allow in the key policy carries a wildcard or any other cryptographic use', () => {
    const crypto = /^kms:(Decrypt|Encrypt|ReEncrypt|GenerateDataKey|Sign|Verify|CreateGrant|DeriveSharedSecret|GenerateMac|\*)/;
    for (const s of keyPolicy.filter((x) => x.Effect === 'Allow')) {
      for (const a of s.Action) {
        expect(a.includes('*')).toBe(false);
        if (crypto.test(a)) expect(s.Principal).toEqual({ AWS: roleRef });
      }
    }
    const publicKey = keyPolicy.filter((s) => s.Effect === 'Allow' && s.Action.includes('kms:GetPublicKey'));
    expect(publicKey).toHaveLength(1);
    expect(publicKey[0].Action).toEqual(['kms:GetPublicKey']);
  });

  test('the role has no managed policy: not SecretsManagerReadWrite, nothing else', () => {
    expect(role.props.ManagedPolicyArns).toBeUndefined();
    expect(JSON.stringify(role.props)).not.toContain('SecretsManagerReadWrite');
    const attached = Object.values(r).filter((x: any) => x.Type === 'AWS::IAM::Policy' &&
      JSON.stringify(x.Properties.Roles).includes(role.id));
    expect(attached).toHaveLength(1);
  });

  test('the role decrypts with this key only, and reads one secret only', () => {
    const kms = rolePolicy.filter((s) => s.Action.some((a: string) => a.startsWith('kms:')));
    expect(kms).toHaveLength(1);
    expect(kms[0].Action).toEqual(['kms:Decrypt']);
    expect(kms[0].Resource).toEqual(keyRef);
    expect(kms[0].Condition).toEqual({ StringEquals: { 'kms:EncryptionAlgorithm': NARRATIVE_SEALING_ALGORITHM } });
    const sm = rolePolicy.filter((s) => s.Action.some((a: string) => a.startsWith('secretsmanager:')));
    expect(sm).toHaveLength(1);
    expect(sm[0].Action).toEqual(['secretsmanager:GetSecretValue']);
    expect(JSON.stringify(sm[0].Resource)).toContain(':secret:polis-narrative-login-*');
  });

  test('the role holds exactly these actions, and no wildcard except where AWS has no resource type', () => {
    const actions = rolePolicy.flatMap((s) => s.Action).sort();
    expect(actions).toEqual([
      'autoscaling:TerminateInstanceInAutoScalingGroup',
      'ecr:BatchCheckLayerAvailability', 'ecr:BatchGetImage', 'ecr:GetAuthorizationToken',
      'ecr:GetDownloadUrlForLayer', 'kms:Decrypt', 'logs:CreateLogStream', 'logs:PutLogEvents',
      'secretsmanager:GetSecretValue',
    ]);
    for (const s of rolePolicy) {
      if (s.Resource === '*') expect(s.Action).toEqual(['ecr:GetAuthorizationToken']);
    }
  });

  test('the Delphi role may size this one group and nothing wider', () => {
    const policy = only(r, 'AWS::IAM::Policy', 'NarrativeBoxDelphiStartsNarrativeBox').props;
    const delphiRoleId = byType(r, 'AWS::IAM::Role', 'DelphiInstanceRole')[0][0];
    expect(policy.Roles).toEqual([{ Ref: delphiRoleId }]);
    const st = statements(policy.PolicyDocument);
    const size = st.find((s) => s.Action.includes('autoscaling:SetDesiredCapacity'))!;
    expect(size.Action.sort()).toEqual(['autoscaling:SetDesiredCapacity', 'autoscaling:TerminateInstanceInAutoScalingGroup']);
    expect(JSON.stringify(size.Resource)).toContain(':autoScalingGroupName/polis-narrative-box');
    expect(st.flatMap((s) => s.Action).sort()).toEqual([
      'autoscaling:DescribeAutoScalingGroups', 'autoscaling:SetDesiredCapacity',
      'autoscaling:TerminateInstanceInAutoScalingGroup',
    ]);
  });

  test('nothing in the stack may pass the narrative role or launch with it', () => {
    for (const [, p] of byType(r, 'AWS::IAM::Policy', '')) {
      for (const s of statements(p.Properties.PolicyDocument)) {
        if (s.Action.some((a: string) => a === 'iam:PassRole' || a === 'iam:*' || a === '*')) {
          expect(JSON.stringify(s.Resource)).not.toContain(role.id);
          expect(s.Resource).not.toEqual('*');
        }
      }
    }
  });

  test('the template: one x86 nano type, IMDSv2, encrypted gp3, shutdown terminates', () => {
    const d = template.LaunchTemplateData;
    expect(template.LaunchTemplateName).toBe(NARRATIVE_BOX_NAME);
    expect(d.InstanceType).toBe(NARRATIVE_BOX_INSTANCE_TYPE);
    expect(d.MetadataOptions.HttpTokens).toBe('required');
    expect(d.MetadataOptions.HttpPutResponseHopLimit).toBe(1);
    expect(d.InstanceInitiatedShutdownBehavior).toBe('terminate');
    expect(d.BlockDeviceMappings).toHaveLength(1);
    expect(d.BlockDeviceMappings[0].Ebs).toMatchObject({ VolumeType: 'gp3', Encrypted: true, DeleteOnTermination: true });
  });

  test('no inbound rule; the database admits the box on 5432 only', () => {
    const sg = only(r, 'AWS::EC2::SecurityGroup', 'NarrativeBoxBoxSg');
    expect(sg.props.SecurityGroupIngress).toBeUndefined();
    const toSg = Object.values(r).filter((x: any) => x.Type === 'AWS::EC2::SecurityGroupIngress' &&
      JSON.stringify(x.Properties.GroupId).includes(sg.id));
    expect(toSg).toEqual([]);
    const fromSg = Object.values(r).filter((x: any) => x.Type === 'AWS::EC2::SecurityGroupIngress' &&
      JSON.stringify(x.Properties.SourceSecurityGroupId ?? '').includes(sg.id)) as any[];
    expect(fromSg).toHaveLength(1);
    expect(fromSg[0].Properties).toMatchObject({ IpProtocol: 'tcp', FromPort: 5432, ToPort: 5432 });
  });

  test('the group holds 0 to 1 box and no desired size, so a deploy never resets it', () => {
    const g = only(r, 'AWS::AutoScaling::AutoScalingGroup', 'NarrativeBoxGroup').props;
    expect(g.AutoScalingGroupName).toBe(NARRATIVE_BOX_NAME);
    expect(g.MinSize).toBe('0');
    expect(g.MaxSize).toBe('1');
    expect(g.DesiredCapacity).toBeUndefined();
  });

  test('user data arms the hard cap before anything that can fail, and pulls by digest', () => {
    const ud = userData(template);
    const cap = ud.indexOf('shutdown -h +' + (NARRATIVE_BOX_HARD_CAP_MINUTES + 5));
    expect(cap).toBeGreaterThan(-1);
    for (const later of ['dnf install', 'secretsmanager get-secret-value', 'docker pull', 'docker run']) {
      expect(ud.indexOf(later)).toBeGreaterThan(cap);
    }
    expect(ud).toContain('@' + DIGEST);
    expect(ud).toContain('--should-decrement-desired-capacity');
    expect(ud).toContain('--ulimit core=0');
    expect(ud).not.toMatch(/:latest/);
  });

  test('without a digest the box starts nothing and leaves its group', () => {
    const noDigest = synth({ enableNarrativeBox: true }).Resources;
    const ud = userData(only(noDigest, 'AWS::EC2::LaunchTemplate', 'NarrativeBoxLaunchTemplate').props);
    expect(ud).toContain('no image digest configured');
    expect(ud).not.toContain('docker run');
  });

  test('a malformed digest is refused at synth', () => {
    expect(() => synth({ enableNarrativeBox: true, narrativeBoxImageDigest: 'latest' })).toThrow(/narrativeBoxImageDigest/);
  });
});
